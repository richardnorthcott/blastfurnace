// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Weld's gateway: the Slack-facing end (spec §15, §15.3 to §15.6).
//!
//! A gateway operator makes one Slack app (from [`manifest`]) and gives
//! this server its client id, client secret and signing secret. Slack
//! teams install the app (OAuth, or an admin pastes a bot token for a
//! self-run app); a Slack admin then runs `/weld connect <code>` in the
//! channel to weld, with the code the other company's admin made. From
//! then on the gateway relays the channel's new messages to the company's
//! server and posts the company's people's messages as the app, each
//! labelled with name, company and "via <product>".
//!
//! Zero-copy: the gateway keeps the installs (tokens in the encrypted
//! database), the link records, people's display names for a day, and a
//! delivery queue of at most 24 hours. Messages leave the queue as soon as
//! the company's server has them.

use super::to_company;
use crate::federation;
use crate::slack::{self, text, Api};
use crate::{db, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::http::HeaderMap;
use blastfurnace_engine::Store;
use blastfurnace_proto::weld::{self as w, Approval, Inbound, Invite, Outbound, Plan, DIRECT};
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

/// The bot scopes the app asks for: one channel's messages, reactions and
/// people's names, and the `/weld` command. No admin, search, history
/// export or direct-message scopes.
pub const SCOPES: &[&str] = &[
    "channels:history",
    "channels:join",
    "channels:read",
    "chat:write",
    "commands",
    "groups:history",
    "groups:read",
    "reactions:read",
    "team:read",
    "users:read",
];
/// The events the app subscribes to.
pub const EVENTS: &[&str] = &[
    "app_uninstalled",
    "channel_left",
    "group_left",
    "message.channels",
    "message.groups",
    "reaction_added",
    "reaction_removed",
    "tokens_revoked",
];
const DAY_MS: i64 = 24 * 3600 * 1000;

// MARK: settings

/// The gateway operator's settings. Secrets are kept apart and never
/// answered.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub enabled: bool,
    /// The product people's messages are "via" in Slack.
    #[serde(default = "default_product")]
    pub product: String,
    /// The Slack app's name.
    #[serde(default = "default_app")]
    pub app_name: String,
    /// The Slack app's client id, for OAuth installs.
    #[serde(default)]
    pub client_id: String,
    /// Listed in the Slack Marketplace (it starts as an unlisted beta).
    #[serde(default)]
    pub listed: bool,
    /// For tests: another Web API address (http://127.0.0.1 in debug builds).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api: String,
}

fn default_product() -> String {
    "Blastfurnace".into()
}

fn default_app() -> String {
    "Blastfurnace Weld".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            product: default_product(),
            app_name: default_app(),
            client_id: String::new(),
            listed: false,
            api: String::new(),
        }
    }
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get("weld_gateway")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

fn secrets(s: &Store) -> Value {
    s.meta_get("weld_gateway_secrets")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_else(|| json!({}))
}

fn api_base(st: &Settings) -> String {
    if !st.api.is_empty() && slack::safe_base(&st.api) {
        st.api.trim_end_matches('/').to_string()
    } else {
        slack::API.to_string()
    }
}

/// Where Slack and people reach this server: the federation address, else
/// the configured public address.
fn public_url(srv: &crate::Server, s: &Store) -> String {
    let f = federation::settings(s).url;
    let u = if f.is_empty() {
        srv.config.public_url.clone()
    } else {
        f
    };
    u.trim_end_matches('/').to_string()
}

/// This server's own name for itself in notices: its federation domain.
fn own_domain(s: &Store) -> String {
    let d = federation::settings(s).domain;
    if d.is_empty() {
        "this server".into()
    } else {
        d
    }
}

pub fn well_known(srv: &crate::Server, s: &Store) -> Option<Value> {
    let st = settings(s);
    if !st.enabled {
        return None;
    }
    let base = public_url(srv, s);
    Some(json!({
        "gateway": true,
        "product": st.product,
        "app_name": st.app_name,
        "install": format!("{base}/v1/weld/slack/install"),
        "listed": st.listed,
    }))
}

/// A Slack app manifest for this gateway, to paste at api.slack.com/apps
/// ("Create New App", "From a manifest").
pub fn manifest(srv: &crate::Server, s: &Store) -> Value {
    let st = settings(s);
    let base = public_url(srv, s);
    json!({
        "_metadata": {"major_version": 1, "minor_version": 1},
        "display_information": {
            "name": st.app_name,
            "description": format!("Work with another company's {} team from this channel.", st.product),
            "long_description": format!(
                "Weld links one channel with a space at a company that uses {}. New messages and replies in the channel are shared with that company's space, and their people's messages arrive here from this app, labelled with their name, company and \u{201c}via {}\u{201d}. A workspace admin chooses each channel with /weld connect and can end it with /weld disconnect. History before the link is never shared, and Slack messages are never used to train AI.",
                st.product, st.product
            ),
            "background_color": "#3b2416",
        },
        "features": {
            "bot_user": {"display_name": st.app_name, "always_online": true},
            "slash_commands": [{
                "command": "/weld",
                "url": format!("{base}/v1/weld/slack/commands"),
                "description": "Weld this channel with another company's space",
                "usage_hint": "connect <code> | status | disconnect",
                "should_escape": false,
            }],
        },
        "oauth_config": {
            "redirect_urls": [format!("{base}/v1/weld/slack/oauth")],
            "scopes": {"bot": SCOPES},
        },
        "settings": {
            "event_subscriptions": {
                "request_url": format!("{base}/v1/weld/slack/events"),
                "bot_events": EVENTS,
            },
            "org_deploy_enabled": false,
            "socket_mode_enabled": false,
            "token_rotation_enabled": false,
        },
    })
}

#[derive(Debug, Deserialize)]
pub struct SettingsReq {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub product: Option<String>,
    #[serde(default)]
    pub app_name: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub signing_secret: Option<String>,
    #[serde(default)]
    pub listed: Option<bool>,
    #[serde(default)]
    pub api: Option<String>,
}

fn name_ok(n: &str) -> bool {
    !n.trim().is_empty() && n.len() <= 35 && !n.chars().any(|c| c.is_control())
}

pub fn set_settings(s: &Store, actor: &str, b: &SettingsReq) -> Result<()> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins run the Weld gateway"
    );
    let mut st = settings(s);
    let mut sec = secrets(s);
    if let Some(v) = &b.product {
        ensure!(name_ok(v), "invalid: product is 1 to 35 characters");
        st.product = v.trim().into();
    }
    if let Some(v) = &b.app_name {
        ensure!(name_ok(v), "invalid: app_name is 1 to 35 characters");
        st.app_name = v.trim().into();
    }
    if let Some(v) = &b.client_id {
        ensure!(
            v.len() <= 64 && v.bytes().all(|c| c.is_ascii_digit() || c == b'.'),
            "invalid: client_id is the app's Client ID (digits and dots)"
        );
        st.client_id = v.clone();
    }
    for (k, v) in [
        ("client_secret", &b.client_secret),
        ("signing_secret", &b.signing_secret),
    ] {
        if let Some(v) = v {
            let v = v.trim();
            ensure!(
                v.is_empty()
                    || (v.len() >= 16
                        && v.len() < 256
                        && v.bytes().all(|c| c.is_ascii_alphanumeric())),
                "invalid: {k} is from the app's Basic Information page"
            );
            sec[k] = json!(v);
        }
    }
    if let Some(v) = &b.api {
        ensure!(
            v.is_empty() || slack::safe_base(v),
            "invalid: api is only for tests"
        );
        st.api = v.clone();
    }
    if let Some(v) = b.listed {
        st.listed = v;
    }
    if let Some(v) = b.enabled {
        if v {
            ensure!(
                sec["signing_secret"]
                    .as_str()
                    .is_some_and(|x| !x.is_empty()),
                "invalid: set the Slack app's signing_secret first"
            );
        }
        st.enabled = v;
    }
    s.meta_set("weld_gateway", &serde_json::to_string(&st)?)?;
    s.meta_set("weld_gateway_secrets", &sec.to_string())?;
    db::audit(
        s,
        actor,
        "weld_gateway",
        if st.enabled { "on" } else { "off" },
    )?;
    Ok(())
}

/// What a server admin sees: the settings (never secrets), installs,
/// links, the manifest and the install address.
pub fn admin_view(srv: &crate::Server, s: &Store, actor: &str) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins run the Weld gateway"
    );
    let st = settings(s);
    let sec = secrets(s);
    let mut installs = vec![];
    let mut q = s.conn().prepare(
        "SELECT team, team_name, team_domain, bot_user, plan, installed_at, state FROM weld_gw_installs ORDER BY installed_at",
    )?;
    for r in q.query_map([], |r| {
        Ok(
            json!({"team": r.get::<_, String>(0)?, "team_name": r.get::<_, String>(1)?,
            "team_domain": r.get::<_, String>(2)?, "bot_user": r.get::<_, String>(3)?,
            "plan": r.get::<_, String>(4)?, "installed_at": r.get::<_, i64>(5)?,
            "state": r.get::<_, String>(6)?}),
        )
    })? {
        installs.push(r?);
    }
    let links: Vec<Value> = all_links(s)?.iter().map(GwLink::json).collect();
    let queued: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM weld_gw_queue", [], |r| r.get(0))?;
    let base = public_url(srv, s);
    Ok(json!({
        "enabled": st.enabled, "product": st.product, "app_name": st.app_name,
        "client_id": st.client_id, "listed": st.listed,
        "has_client_secret": sec["client_secret"].as_str().is_some_and(|x| !x.is_empty()),
        "has_signing_secret": sec["signing_secret"].as_str().is_some_and(|x| !x.is_empty()),
        "install_url": format!("{base}/v1/weld/slack/install"),
        "events_url": format!("{base}/v1/weld/slack/events"),
        "commands_url": format!("{base}/v1/weld/slack/commands"),
        "redirect_url": format!("{base}/v1/weld/slack/oauth"),
        "manifest": manifest(srv, s),
        "installs": installs, "links": links, "queued": queued,
    }))
}

// MARK: installs

#[derive(Clone)]
pub(crate) struct Install {
    pub team: String,
    pub team_name: String,
    pub team_domain: String,
    pub bot_user: String,
    pub bot_id: String,
    pub bot_token: String,
    pub plan: Plan,
}

impl Install {
    fn api(&self, base: &str) -> Api {
        Api::new(base, &self.bot_token)
    }

    /// A message the app itself sent: never relayed back (echo).
    fn mine(&self, m: &Value) -> bool {
        (!self.bot_id.is_empty() && m["bot_id"].as_str() == Some(&self.bot_id))
            || m["user"].as_str() == Some(&self.bot_user)
    }

    fn team_url(&self) -> String {
        if self.team_domain.is_empty() {
            String::new()
        } else {
            format!("https://{}/", self.team_domain)
        }
    }
}

fn plan_of(p: &str) -> Plan {
    serde_json::from_value(json!(p)).unwrap_or_default()
}

fn plan_str(p: Plan) -> &'static str {
    match p {
        Plan::Free => "free",
        Plan::Paid => "paid",
        Plan::Unknown => "unknown",
    }
}

fn install(s: &Store, team: &str) -> Result<Option<Install>> {
    Ok(s.conn()
        .query_row(
            "SELECT team, team_name, team_domain, bot_user, bot_id, secret, plan FROM weld_gw_installs
             WHERE team = ?1 AND state = 'installed'",
            [team],
            |r| {
                let sec: Value = serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default();
                Ok(Install {
                    team: r.get(0)?,
                    team_name: r.get(1)?,
                    team_domain: r.get(2)?,
                    bot_user: r.get(3)?,
                    bot_id: r.get(4)?,
                    bot_token: sec["bot_token"].as_str().unwrap_or("").into(),
                    plan: plan_of(&r.get::<_, String>(6)?),
                })
            },
        )
        .optional()?)
}

/// Saves an install from its bot token: who the app is (auth.test) and the
/// workspace's name, address and plan (team.info).
async fn save_install(srv: &Shared, token: &str, by: &str) -> Result<Value> {
    let base = srv.with_store(|s| Ok(api_base(&settings(s))))?;
    let api = Api::new(&base, token);
    let me = api.call("auth.test", &[]).await?;
    let team = me["team_id"]
        .as_str()
        .context("Slack didn't say which workspace")?
        .to_string();
    ensure!(
        team.bytes().all(|b| b.is_ascii_alphanumeric()) && team.len() <= 32,
        "Slack gave a strange team id"
    );
    let bot_user = me["user_id"]
        .as_str()
        .context("Slack didn't say who the app is")?
        .to_string();
    let bot_id = me["bot_id"].as_str().unwrap_or("").to_string();
    let info = api
        .call("team.info", &[("team", &team)])
        .await
        .unwrap_or_default();
    let t = &info["team"];
    let name = [t["name"].as_str(), me["team"].as_str()]
        .into_iter()
        .flatten()
        .find(|n| !n.trim().is_empty())
        .unwrap_or("Slack")
        .to_string();
    let domain = match t["domain"].as_str() {
        Some(d) if !d.is_empty() => format!("{d}.slack.com"),
        _ => me["url"]
            .as_str()
            .and_then(|u| u.strip_prefix("https://"))
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_default(),
    };
    let plan = if t.is_object() {
        Plan::from_slack(t["plan"].as_str())
    } else {
        Plan::Unknown
    };
    let (by, tk) = (by.to_string(), token.to_string());
    let (team2, name2, dom2, bu, bi) = (
        team.clone(),
        name.clone(),
        domain.clone(),
        bot_user.clone(),
        bot_id.clone(),
    );
    srv.with_store(move |s| {
        s.conn().execute(
            "INSERT INTO weld_gw_installs(team, team_name, team_domain, bot_user, bot_id, secret, plan, installed_by, installed_at, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'installed')
             ON CONFLICT(team) DO UPDATE SET team_name = excluded.team_name, team_domain = excluded.team_domain,
               bot_user = excluded.bot_user, bot_id = excluded.bot_id, secret = excluded.secret, plan = excluded.plan,
               installed_by = excluded.installed_by, installed_at = excluded.installed_at, state = 'installed'",
            params![team2, crate::forge::clip(&name2, 120), dom2, bu, bi, json!({"bot_token": tk}).to_string(), plan_str(plan), by, now_ms()],
        )?;
        db::audit(s, &by, "weld_installed", &team2)?;
        Ok(())
    })?;
    Ok(
        json!({"team": team, "team_name": name, "team_domain": domain, "bot_user": bot_user, "plan": plan_str(plan)}),
    )
}

/// A server admin installs with a bot token from a Slack app made from
/// the manifest (a self-run gateway, or a direct link).
pub async fn add_install(srv: &Shared, actor: &str, token: &str) -> Result<Value> {
    let a = actor.to_string();
    srv.with_store(|s| {
        ensure!(
            db::is_admin(s, &a)?,
            "forbidden: server admins run the Weld gateway"
        );
        ensure!(
            settings(s).enabled,
            "invalid: turn the Weld gateway on first"
        );
        Ok(())
    })?;
    let t = token.trim();
    ensure!(
        t.starts_with("xoxb-") && t.len() < 512 && t.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: bot_token is the app's Bot User OAuth Token (xoxb-…)"
    );
    save_install(srv, t, actor).await
}

/// The address a Slack admin opens to install the app.
pub fn install_start(srv: &crate::Server, s: &Store) -> Result<String> {
    let st = settings(s);
    ensure!(
        st.enabled && !st.client_id.is_empty(),
        "not found: this server doesn't offer a Weld app to install"
    );
    let state = new_id("st");
    s.conn()
        .execute("DELETE FROM weld_gw_states WHERE until < ?1", [now_ms()])?;
    s.conn().execute(
        "INSERT INTO weld_gw_states(state, until) VALUES (?1, ?2)",
        params![state, now_ms() + 15 * 60_000],
    )?;
    let redirect = format!("{}/v1/weld/slack/oauth", public_url(srv, s));
    Ok(format!(
        "https://slack.com/oauth/v2/authorize?client_id={}&scope={}&redirect_uri={}&state={state}",
        enc(&st.client_id),
        enc(&SCOPES.join(",")),
        enc(&redirect)
    ))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Slack sends the installing admin back here with a code.
pub async fn oauth(srv: &Shared, code: &str, state: &str) -> Result<Value> {
    let st2 = state.to_string();
    let (st, sec, redirect) = srv.with_store(|s| {
        let n = s.conn().execute(
            "DELETE FROM weld_gw_states WHERE state = ?1 AND until >= ?2",
            params![st2, now_ms()],
        )?;
        ensure!(n == 1, "forbidden: this install link expired; start again");
        Ok((
            settings(s),
            secrets(s),
            format!("{}/v1/weld/slack/oauth", public_url(srv, s)),
        ))
    })?;
    ensure!(st.enabled, "not found");
    ensure!(
        !code.is_empty() && code.len() < 512 && code.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: no code"
    );
    let v = Api::new(&api_base(&st), "")
        .call(
            "oauth.v2.access",
            &[
                ("client_id", &st.client_id),
                ("client_secret", sec["client_secret"].as_str().unwrap_or("")),
                ("code", code),
                ("redirect_uri", &redirect),
            ],
        )
        .await?;
    let token = v["access_token"]
        .as_str()
        .filter(|t| t.starts_with("xoxb-"))
        .context("Slack gave no bot token")?;
    let by = v["authed_user"]["id"]
        .as_str()
        .unwrap_or("slack")
        .to_string();
    save_install(srv, token, &format!("slack:{by}")).await
}

/// The app was uninstalled or its token revoked: forget the token and end
/// the team's links.
async fn uninstall(srv: &Shared, team: &str) -> Result<()> {
    let t = team.to_string();
    let ended = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE weld_gw_installs SET state = 'removed', secret = '{}' WHERE team = ?1",
            [&t],
        )?;
        let ls: Vec<GwLink> = all_links(s)?
            .into_iter()
            .filter(|l| l.team == t && matches!(l.state.as_str(), "pending" | "active"))
            .collect();
        for l in &ls {
            set_state(s, &l.id, "disconnected")?;
        }
        Ok(ls)
    })?;
    for l in ended {
        let body = json!({"link": l.id, "state": "disconnected", "reason": "the Slack app was uninstalled"});
        if let Err(e) = to_company(srv, &l.company, &l.company_url, "link", &body).await {
            crate::report!("weld: couldn't tell {} about {}: {e:#}", l.company, l.id);
        }
    }
    Ok(())
}

// MARK: links

#[derive(Debug, Clone)]
pub(crate) struct GwLink {
    pub id: String,
    pub company: String,
    pub company_url: String,
    pub company_key: String,
    pub company_name: String,
    pub space_name: String,
    pub team: String,
    pub channel: String,
    pub channel_name: String,
    pub state: String,
    pub retention_days: u32,
    pub approved_by: String,
    pub expires_at: i64,
}

impl GwLink {
    fn json(&self) -> Value {
        json!({"id": self.id, "company": self.company, "company_name": self.company_name,
            "space_name": self.space_name, "team": self.team, "channel": self.channel,
            "channel_name": self.channel_name, "state": self.state,
            "retention_days": self.retention_days, "approved_by": self.approved_by,
            "expires_at": self.expires_at})
    }
}

const GW_COLS: &str = "id, company, company_url, company_key, company_name, space_name, team, channel, channel_name, state, retention_days, approved_by, expires_at";

fn gw_row(r: &rusqlite::Row) -> rusqlite::Result<GwLink> {
    Ok(GwLink {
        id: r.get(0)?,
        company: r.get(1)?,
        company_url: r.get(2)?,
        company_key: r.get(3)?,
        company_name: r.get(4)?,
        space_name: r.get(5)?,
        team: r.get(6)?,
        channel: r.get(7)?,
        channel_name: r.get(8)?,
        state: r.get(9)?,
        retention_days: r.get(10)?,
        approved_by: r.get(11)?,
        expires_at: r.get(12)?,
    })
}

fn all_links(s: &Store) -> Result<Vec<GwLink>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {GW_COLS} FROM weld_gw_links ORDER BY created_at"
    ))?;
    let v = q.query_map([], gw_row)?.collect::<Result<_, _>>()?;
    Ok(v)
}

fn link(s: &Store, id: &str) -> Result<Option<GwLink>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {GW_COLS} FROM weld_gw_links WHERE id = ?1"),
            [id],
            gw_row,
        )
        .optional()?)
}

/// The link of a channel that is pending or active.
fn link_at(s: &Store, team: &str, channel: &str) -> Result<Option<GwLink>> {
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT {GW_COLS} FROM weld_gw_links WHERE team = ?1 AND channel = ?2 AND state IN ('pending', 'active')"
            ),
            params![team, channel],
            gw_row,
        )
        .optional()?)
}

fn set_state(s: &Store, id: &str, state: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE weld_gw_links SET state = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, state, now_ms()],
    )?;
    if !matches!(state, "pending" | "active") {
        s.conn()
            .execute("DELETE FROM weld_gw_queue WHERE link = ?1", [id])?;
    }
    Ok(())
}

/// How the company is named in Slack: its name and domain.
fn company_line(s: &Store, l: &GwLink) -> String {
    let d = if l.company == DIRECT {
        own_domain(s)
    } else {
        l.company.clone()
    };
    format!("*{}* ({d})", l.company_name)
}

fn own_key(s: &Store) -> Result<String> {
    Ok(federation::key(s)?.public().to_b64())
}

/// The verification code both admins see.
fn verify_code(s: &Store, l: &GwLink) -> Result<String> {
    let (company_key, gateway_key) = if l.company == DIRECT {
        (own_key(s)?, String::new())
    } else {
        (l.company_key.clone(), own_key(s)?)
    };
    Ok(w::verification_code(
        &l.id,
        &company_key,
        &gateway_key,
        &l.team,
        &l.channel,
    ))
}

// MARK: Slack people

/// A Slack person's display name and whether they're a workspace admin,
/// from a day's cache or users.info.
async fn person(srv: &Shared, base: &str, i: &Install, user: &str) -> (String, bool) {
    let (t, u) = (i.team.clone(), user.to_string());
    let cached: Option<(String, bool, i64)> = srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT name, admin, fetched_at FROM weld_gw_users WHERE team = ?1 AND user = ?2",
                    params![t, u],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })
        .ok()
        .flatten();
    if let Some((n, a, at)) = &cached {
        if now_ms() - at < DAY_MS {
            return (n.clone(), *a);
        }
    }
    match i.api(base).call("users.info", &[("user", user)]).await {
        Ok(v) => {
            let usr = &v["user"];
            let p = &usr["profile"];
            let name = [
                p["display_name"].as_str(),
                p["real_name"].as_str(),
                usr["real_name"].as_str(),
                usr["name"].as_str(),
            ]
            .into_iter()
            .flatten()
            .find(|n| !n.trim().is_empty())
            .unwrap_or(user)
            .trim()
            .to_string();
            let name = crate::forge::clip(&name, 80);
            let admin = usr["is_admin"] == true
                || usr["is_owner"] == true
                || usr["is_primary_owner"] == true;
            let (t, u, n2) = (i.team.clone(), user.to_string(), name.clone());
            let _ = srv.with_store(|s| {
                s.conn().execute(
                    "INSERT INTO weld_gw_users(team, user, name, admin, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(team, user) DO UPDATE SET name = excluded.name, admin = excluded.admin, fetched_at = excluded.fetched_at",
                    params![t, u, n2, admin, now_ms()],
                )?;
                Ok(())
            });
            (name, admin)
        }
        Err(_) => cached
            .map(|c| (c.0, c.1))
            .unwrap_or_else(|| (user.to_string(), false)),
    }
}

// MARK: events from Slack

fn header<'a>(h: &'a HeaderMap, k: &str) -> &'a str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// Checks Slack's request signature with the app's signing secret.
fn check_slack(srv: &Shared, h: &HeaderMap, body: &[u8]) -> Result<Settings> {
    let (st, sec) = srv.with_store(|s| Ok((settings(s), secrets(s))))?;
    ensure!(st.enabled, "not found: this server isn't a Weld gateway");
    let secret = sec["signing_secret"].as_str().unwrap_or("");
    ensure!(!secret.is_empty(), "forbidden: no signing secret");
    slack::verify(
        secret,
        header(h, "x-slack-request-timestamp"),
        header(h, "x-slack-signature"),
        body,
        now_ms() / 1000,
    )?;
    Ok(st)
}

/// Slack's Events API. Every request is signed; events are queued for the
/// company and the answer goes back at once.
pub async fn events(srv: &Shared, h: &HeaderMap, body: &[u8]) -> Result<Value> {
    let st = check_slack(srv, h, body)?;
    let p: Value = serde_json::from_slice(body).map_err(|_| anyhow!("invalid: not JSON"))?;
    if p["type"] == "url_verification" {
        return Ok(json!({"challenge": p["challenge"]}));
    }
    if p["type"] != "event_callback" {
        return Ok(json!({"ok": true}));
    }
    if let Some(eid) = p["event_id"].as_str() {
        let eid = eid.to_string();
        let fresh = srv.with_store(|s| {
            s.conn().execute(
                "DELETE FROM weld_gw_seen WHERE at < ?1",
                [now_ms() - DAY_MS],
            )?;
            Ok(s.conn().execute(
                "INSERT OR IGNORE INTO weld_gw_seen(id, at) VALUES (?1, ?2)",
                params![eid, now_ms()],
            )? == 1)
        })?;
        if !fresh {
            return Ok(json!({"ok": true}));
        }
    }
    if let Err(e) = on_event(srv, &st, &p).await {
        crate::report!("weld: {e:#}");
    }
    Ok(json!({"ok": true}))
}

async fn on_event(srv: &Shared, st: &Settings, p: &Value) -> Result<()> {
    let team = p["team_id"].as_str().unwrap_or("").to_string();
    let ev = &p["event"];
    let kind = ev["type"].as_str().unwrap_or("");
    if matches!(kind, "app_uninstalled" | "tokens_revoked") {
        return uninstall(srv, &team).await;
    }
    let t2 = team.clone();
    let Some(inst) = srv.with_store(|s| install(s, &t2))? else {
        return Ok(());
    };
    let base = api_base(st);
    let channel = match kind {
        "reaction_added" | "reaction_removed" => ev["item"]["channel"].as_str(),
        _ => ev["channel"].as_str(),
    }
    .unwrap_or("")
    .to_string();
    let (t2, c2) = (team.clone(), channel.clone());
    let Some(l) = srv.with_store(|s| link_at(s, &t2, &c2))? else {
        return Ok(());
    };
    if matches!(kind, "channel_left" | "group_left") {
        let id = l.id.clone();
        srv.with_store(|s| set_state(s, &id, "disconnected"))?;
        let body = json!({"link": l.id, "state": "disconnected", "reason": "the app was removed from the channel"});
        to_company(srv, &l.company, &l.company_url, "link", &body).await?;
        return Ok(());
    }
    if l.state != "active" {
        return Ok(());
    }
    let msg = match kind {
        "message" => render(srv, &base, &inst, &l, ev).await?,
        "reaction_added" | "reaction_removed" => {
            let item = &ev["item"];
            match (
                ev["user"].as_str(),
                item["ts"].as_str(),
                ev["reaction"].as_str().and_then(text::emoji),
            ) {
                (Some(u), Some(ts), Some(e)) if item["type"] == "message" && u != inst.bot_user => {
                    Some(Inbound::Reaction {
                        ts: ts.into(),
                        user: u.into(),
                        emoji: e.into(),
                        on: kind == "reaction_added",
                    })
                }
                _ => None,
            }
        }
        _ => None,
    };
    if let Some(m) = msg {
        let id = l.id.clone();
        srv.with_store(|s| {
            s.conn().execute(
                "INSERT INTO weld_gw_queue(link, json, queued_at) VALUES (?1, ?2, ?3)",
                params![id, serde_json::to_string(&m)?, now_ms()],
            )?;
            Ok(())
        })?;
        WAKE.send_modify(|n| *n += 1);
    }
    Ok(())
}

/// A Slack message as what the company files: who, the text as Markdown,
/// files as links. The app's own messages (and joins, topic changes and
/// the like) give nothing.
async fn render(
    srv: &Shared,
    base: &str,
    i: &Install,
    l: &GwLink,
    ev: &Value,
) -> Result<Option<Inbound>> {
    let (m, edit) = match ev["subtype"].as_str() {
        None | Some("thread_broadcast" | "file_share" | "bot_message" | "me_message") => {
            (ev, false)
        }
        Some("message_changed") => {
            let prev = &ev["previous_message"];
            let m = &ev["message"];
            if prev.is_object() && prev["text"] == m["text"] && prev["files"] == m["files"] {
                return Ok(None);
            }
            (m, true)
        }
        Some("message_deleted") => {
            return Ok(ev["deleted_ts"]
                .as_str()
                .or(ev["previous_message"]["ts"].as_str())
                .map(|ts| Inbound::Delete { ts: ts.into() }));
        }
        _ => return Ok(None),
    };
    if i.mine(m) {
        return Ok(None);
    }
    let Some(ts) = m["ts"].as_str() else {
        return Ok(None);
    };
    let user = m["user"].as_str().unwrap_or("").to_string();
    let name = if user.is_empty() {
        [m["username"].as_str(), m["bot_profile"]["name"].as_str()]
            .into_iter()
            .flatten()
            .find(|n| !n.trim().is_empty())
            .unwrap_or("A Slack app")
            .to_string()
    } else {
        person(srv, base, i, &user).await.0
    };
    let raw = m["text"].as_str().unwrap_or("");
    let mut names = HashMap::new();
    for u in text::mentioned(raw).into_iter().take(20) {
        let n = person(srv, base, i, &u).await.0;
        names.insert(u, (n, None));
    }
    let mut body = text::from_slack(raw, &names);
    for f in m["files"].as_array().into_iter().flatten().take(10) {
        let fname = [f["name"].as_str(), f["title"].as_str()]
            .into_iter()
            .flatten()
            .find(|n| !n.is_empty())
            .unwrap_or("a file");
        let line = match f["permalink"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
        {
            Some(u) => format!("📎 [{}]({u})", fname.replace(['[', ']'], "")),
            None => format!("📎 {fname}"),
        };
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&line);
    }
    if edit {
        return Ok(Some(Inbound::Edit {
            ts: ts.into(),
            user,
            name,
            text: body,
        }));
    }
    let thread = m["thread_ts"]
        .as_str()
        .filter(|t| *t != ts)
        .map(str::to_string);
    Ok(Some(Inbound::Message {
        permalink: text::permalink(&i.team_url(), &l.channel, ts, thread.as_deref()),
        ts: ts.into(),
        thread_ts: thread,
        user,
        name,
        text: body,
    }))
}

// MARK: the /weld command

/// A form body as pairs.
pub fn form(body: &[u8]) -> HashMap<String, String> {
    let dec = |s: &str| {
        let b = s.as_bytes();
        let mut out = vec![];
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            } else {
                out.push(if b[i] == b'+' { b' ' } else { b[i] });
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (dec(k), dec(v)))
        .collect()
}

fn reply(t: impl Into<String>) -> Value {
    json!({"response_type": "ephemeral", "text": t.into()})
}

/// `/weld connect <code>`, `/weld status`, `/weld disconnect`: answered to
/// the person only.
pub async fn command(srv: &Shared, h: &HeaderMap, body: &[u8]) -> Result<Value> {
    let st = check_slack(srv, h, body)?;
    let f = form(body);
    let g = |k: &str| f.get(k).cloned().unwrap_or_default();
    let (team, channel, user) = (g("team_id"), g("channel_id"), g("user_id"));
    let words: Vec<String> = g("text").split_whitespace().map(str::to_string).collect();
    let t2 = team.clone();
    let Some(inst) = srv.with_store(|s| install(s, &t2))? else {
        return Ok(reply(format!(
            "{} isn't installed in this workspace any more; install it again first.",
            st.app_name
        )));
    };
    let base = api_base(&st);
    let (name, admin) = person(srv, &base, &inst, &user).await;
    let first = words.first().map(|w| w.to_ascii_lowercase());
    match first.as_deref() {
        Some("connect") if words.len() == 2 => {
            connect(srv, &st, &inst, &channel, &name, admin, &words[1]).await
        }
        Some(c) if words.len() == 1 && w::looks_like_code(c) => {
            connect(srv, &st, &inst, &channel, &name, admin, &words[0]).await
        }
        Some("status") => {
            let (t2, c2) = (team.clone(), channel.clone());
            srv.with_store(|s| {
                Ok(reply(match link_at(s, &t2, &c2)? {
                    Some(l) if l.state == "active" => format!(
                        "This channel is welded to “{}” at {}. Verification code {}.",
                        l.space_name,
                        company_line(s, &l),
                        verify_code(s, &l)?
                    ),
                    Some(l) => format!(
                        "Waiting for {}'s admin to approve welding this channel to “{}”. Verification code {}.",
                        l.company_name,
                        l.space_name,
                        verify_code(s, &l)?
                    ),
                    None => "This channel isn't welded.".into(),
                }))
            })
        }
        Some("disconnect") => {
            if !admin {
                return Ok(reply("Only a workspace admin or owner can end a weld."));
            }
            let (t2, c2) = (team.clone(), channel.clone());
            let Some(l) = srv.with_store(|s| link_at(s, &t2, &c2))? else {
                return Ok(reply("This channel isn't welded."));
            };
            let id = l.id.clone();
            srv.with_store(|s| set_state(s, &id, "disconnected"))?;
            let body = json!({"link": l.id, "state": "disconnected", "reason": format!("ended in Slack by {name}")});
            if let Err(e) = to_company(srv, &l.company, &l.company_url, "link", &body).await {
                crate::report!("weld: couldn't tell {} about {}: {e:#}", l.company, l.id);
            }
            ended(&base, &inst, &l).await;
            Ok(reply(format!(
                "Done: this channel is no longer welded to {}.",
                l.company_name
            )))
        }
        _ => Ok(reply(format!(
            "*/weld connect <code>* welds this channel with another company's space, using the code their admin gave you (workspace admins only).\n*/weld status* says what this channel is welded to.\n*/weld disconnect* ends it (workspace admins only).\nMessages from the other company arrive from {}, labelled “via {}”.",
            st.app_name, st.product
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect(
    srv: &Shared,
    st: &Settings,
    inst: &Install,
    channel: &str,
    who: &str,
    admin: bool,
    code: &str,
) -> Result<Value> {
    if !admin {
        return Ok(reply(
            "Only a workspace admin or owner can weld a channel with another company.",
        ));
    }
    if channel.is_empty() || !channel.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(reply("Run this in the channel you want to weld."));
    }
    let (hash, team, ch) = (w::code_hash(code), inst.team.clone(), channel.to_string());
    let found = srv.with_store(|s| {
        if link_at(s, &team, &ch)?.is_some() {
            return Ok(Err(
                "This channel is already welded (or waiting for approval). Run /weld status.",
            ));
        }
        let l: Option<GwLink> = s
            .conn()
            .query_row(
                &format!("SELECT {GW_COLS} FROM weld_gw_links WHERE code_hash = ?1"),
                [&hash],
                gw_row,
            )
            .optional()?;
        Ok(match l {
            Some(l) if l.state == "invited" && l.expires_at > now_ms() => Ok(l),
            _ => Err("That code didn't work: it may be mistyped, used or expired. Ask the other company's admin for a new one."),
        })
    })?;
    let l = match found {
        Ok(l) => l,
        Err(m) => return Ok(reply(m)),
    };
    let base = api_base(st);
    let api = inst.api(&base);
    let info = api
        .call("conversations.info", &[("channel", channel)])
        .await?;
    let c = &info["channel"];
    let channel_name = c["name"].as_str().unwrap_or(channel).to_string();
    if c["is_im"] == true || c["is_mpim"] == true {
        return Ok(reply("Weld works in channels, not direct messages."));
    }
    if c["is_member"] != true {
        if c["is_private"] == true {
            return Ok(reply(format!(
                "Invite {} to this channel first (/invite), then run this again.",
                st.app_name
            )));
        }
        if api
            .call("conversations.join", &[("channel", channel)])
            .await
            .is_err()
        {
            return Ok(reply(format!(
                "{} couldn't join this channel; /invite it, then run this again.",
                st.app_name
            )));
        }
    }
    let (id, t, chn, cn, by) = (
        l.id.clone(),
        inst.team.clone(),
        channel.to_string(),
        crate::forge::clip(&channel_name, 80),
        crate::forge::clip(who, 80),
    );
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE weld_gw_links SET team = ?2, channel = ?3, channel_name = ?4, approved_by = ?5, state = 'pending', updated_at = ?6 WHERE id = ?1",
            params![id, t, chn, cn, by, now_ms()],
        )?;
        Ok(())
    })?;
    let approval = Approval {
        link: l.id.clone(),
        team: inst.team.clone(),
        team_name: inst.team_name.clone(),
        team_domain: inst.team_domain.clone(),
        channel: channel.to_string(),
        channel_name: channel_name.clone(),
        approved_by: who.to_string(),
        plan: inst.plan,
        product: st.product.clone(),
    };
    let sent = to_company(
        srv,
        &l.company,
        &l.company_url,
        "approve",
        &serde_json::to_value(&approval)?,
    )
    .await;
    if let Err(e) = sent {
        let id = l.id.clone();
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE weld_gw_links SET team = '', channel = '', channel_name = '', approved_by = '', state = 'invited', error = ?2 WHERE id = ?1",
                params![id, crate::forge::clip(&format!("{e:#}"), 300)],
            )?;
            Ok(())
        })?;
        return Ok(reply(format!(
            "{}'s server didn't answer ({e}); try again later.",
            l.company_name
        )));
    }
    let id = l.id.clone();
    srv.with_store(|s| {
        let l = link(s, &id)?.context("no such link")?;
        Ok(reply(format!(
            "Approved on this side: #{} will be welded to the space “{}” at {}, whose server proved it holds that domain's key. Their admin approves next; nothing is shared until then. Verification code {} (both admins see it).",
            l.channel_name,
            l.space_name,
            company_line(s, &l),
            verify_code(s, &l)?
        )))
    })
}

/// Posts the notice that the weld ended, and leaves the channel.
async fn ended(base: &str, inst: &Install, l: &GwLink) {
    let api = inst.api(base);
    let t = format!(
        ":broken_chain: This channel is no longer welded to “{}” at {}. Nothing more is shared either way.",
        l.space_name, l.company_name
    );
    let _ = api
        .call("chat.postMessage", &[("channel", &l.channel), ("text", &t)])
        .await;
    let _ = api
        .call("conversations.leave", &[("channel", &l.channel)])
        .await;
}

// MARK: requests from the company

fn from_company(l: &GwLink, from: &str) -> Result<()> {
    ensure!(l.company == from, "not found: no such weld link");
    Ok(())
}

/// One request from a company's server (signed, or in process when
/// direct): `invites`, `accept`, `send` or `link`.
pub async fn handle(srv: &Shared, from: &str, op: &str, body: Value) -> Result<Value> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    ensure!(st.enabled, "not found: this server isn't a Weld gateway");
    match op {
        "invites" => {
            let inv: Invite = serde_json::from_value(body).map_err(|e| anyhow!("invalid: {e}"))?;
            inv.check(now_ms())?;
            if from != DIRECT {
                ensure!(
                    inv.company == from,
                    "forbidden: the invite names another company"
                );
            }
            let f = from.to_string();
            srv.with_store(move |s| {
                let (url, key) = if f == DIRECT {
                    (String::new(), own_key(s)?)
                } else {
                    let p = federation::pinned(s, &f)?.context("forbidden: unknown company")?;
                    (p.url, p.key)
                };
                ensure!(
                    link(s, &inv.id)?.is_none(),
                    "invalid: this link id is taken"
                );
                s.conn().execute(
                    "INSERT INTO weld_gw_links(id, company, company_url, company_key, company_name, space_name, code_hash,
                       state, retention_days, created_at, expires_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'invited', ?8, ?9, ?10, ?9)",
                    params![inv.id, f, url, key, inv.company_name, inv.space_name, inv.code_hash,
                        inv.retention_days, now_ms(), inv.expires_at],
                )?;
                Ok(())
            })?;
            Ok(
                json!({"ok": true, "app_name": st.app_name, "product": st.product,
                "install": format!("{}/v1/weld/slack/install", srv.with_store(|s| Ok(public_url(srv, s)))?),
                "command": "/weld connect"}),
            )
        }
        "accept" => {
            let id = body["link"].as_str().unwrap_or("").to_string();
            let days = body["retention_days"]
                .as_u64()
                .unwrap_or(w::DEFAULT_RETENTION_DAYS as u64);
            ensure!(
                (1..=w::MAX_RETENTION_DAYS as u64).contains(&days),
                "invalid: retention_days"
            );
            let (f, i2) = (from.to_string(), id.clone());
            let (l, inst) = srv.with_store(move |s| {
                let l = link(s, &i2)?.context("not found: no such weld link")?;
                from_company(&l, &f)?;
                ensure!(
                    l.state == "pending",
                    "invalid: the Slack side hasn't approved this link"
                );
                let inst = install(s, &l.team)?.context("the Slack app isn't installed any more")?;
                s.conn().execute(
                    "UPDATE weld_gw_links SET state = 'active', retention_days = ?2, updated_at = ?3 WHERE id = ?1",
                    params![i2, days as i64, now_ms()],
                )?;
                Ok((l, inst))
            })?;
            let keep = w::keep_days(days as u32, inst.plan);
            let notice = srv.with_store(|s| {
                Ok(format!(
                    ":link: This channel is now welded to the space “{}” at {} through {}. New messages, replies, edits and reactions here are shared with {}, who keep them for at most {keep} days; earlier history isn't shared, and Slack messages are never used to train AI. {}'s people post here as this app, labelled “via {}”. A workspace admin can end this at any time with `/weld disconnect`.",
                    l.space_name, company_line(s, &l), st.app_name, l.company_name, l.company_name, st.product
                ))
            })?;
            let v = inst
                .api(&api_base(&st))
                .call(
                    "chat.postMessage",
                    &[("channel", &l.channel), ("text", &notice)],
                )
                .await?;
            Ok(json!({"ok": true, "state": "active", "notice_ts": v["ts"]}))
        }
        "send" => {
            let o: Outbound = serde_json::from_value(body).map_err(|e| anyhow!("invalid: {e}"))?;
            let (f, i2) = (from.to_string(), o.link().to_string());
            let (l, inst) = srv.with_store(move |s| {
                let l = link(s, &i2)?.context("not found: no such weld link")?;
                from_company(&l, &f)?;
                ensure!(l.state == "active", "forbidden: this weld isn't active");
                let inst =
                    install(s, &l.team)?.context("the Slack app isn't installed any more")?;
                Ok((l, inst))
            })?;
            let api = inst.api(&api_base(&st));
            let labelled = |name: &str, text: &str| {
                let t = format!("{}\n{text}", w::label(name, &l.company_name, &st.product));
                crate::forge::clip(&t, 3_900)
            };
            match o {
                Outbound::Post {
                    name,
                    text,
                    thread_ts,
                    ..
                } => {
                    let t = labelled(&name, &text);
                    let mut args = vec![("channel", l.channel.as_str()), ("text", t.as_str())];
                    if let Some(th) = thread_ts.as_deref() {
                        args.push(("thread_ts", th));
                    }
                    let v = api.call("chat.postMessage", &args).await?;
                    let ts = v["ts"]
                        .as_str()
                        .context("Slack didn't say where the message went")?;
                    Ok(json!({"ts": ts}))
                }
                Outbound::Edit { ts, name, text, .. } => {
                    let t = labelled(&name, &text);
                    api.call(
                        "chat.update",
                        &[("channel", &l.channel), ("ts", &ts), ("text", &t)],
                    )
                    .await?;
                    Ok(json!({"ok": true}))
                }
                Outbound::Delete { ts, .. } => {
                    api.call("chat.delete", &[("channel", &l.channel), ("ts", &ts)])
                        .await?;
                    Ok(json!({"ok": true}))
                }
            }
        }
        "link" => {
            let id = body["link"].as_str().unwrap_or("").to_string();
            let state = body["state"].as_str().unwrap_or("").to_string();
            ensure!(
                matches!(state.as_str(), "declined" | "disconnected"),
                "invalid: state is declined or disconnected"
            );
            let (f, i2, s2) = (from.to_string(), id.clone(), state.clone());
            let (l, inst) = srv.with_store(move |s| {
                let l = link(s, &i2)?.context("not found: no such weld link")?;
                from_company(&l, &f)?;
                set_state(s, &i2, &s2)?;
                Ok((l.clone(), install(s, &l.team)?))
            })?;
            if let (Some(inst), "active" | "pending") = (inst, l.state.as_str()) {
                ended(&api_base(&st), &inst, &l).await;
            }
            Ok(json!({"ok": true}))
        }
        _ => bail!("not found"),
    }
}

// MARK: delivery

/// Rung when something is queued; every gateway in the process looks.
static WAKE: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// Sends queued messages to companies, oldest first, one link at a time;
/// a company that can't be reached is retried with backoff for up to 24
/// hours, then its messages are dropped.
pub async fn deliver(srv: &Shared) -> Result<usize> {
    let due: Vec<String> = srv.with_store(|s| {
        s.conn().execute(
            "DELETE FROM weld_gw_queue WHERE queued_at < ?1",
            [now_ms() - w::QUEUE_HOURS * 3_600_000],
        )?;
        let mut q = s
            .conn()
            .prepare("SELECT DISTINCT link FROM weld_gw_queue WHERE next_try <= ?1 ORDER BY id")?;
        let v = q
            .query_map([now_ms()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    let mut sent = 0;
    for id in due {
        let i2 = id.clone();
        let (l, rows) = srv.with_store(move |s| {
            let l = link(s, &i2)?;
            let mut q = s.conn().prepare(
                "SELECT id, json FROM weld_gw_queue WHERE link = ?1 ORDER BY id LIMIT ?2",
            )?;
            let rows: Vec<(i64, String)> = q
                .query_map(params![i2, w::MAX_BATCH as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<_, _>>()?;
            Ok((l, rows))
        })?;
        let Some(l) = l.filter(|l| l.state == "active") else {
            let i2 = id.clone();
            srv.with_store(move |s| {
                s.conn()
                    .execute("DELETE FROM weld_gw_queue WHERE link = ?1", [i2])?;
                Ok(())
            })?;
            continue;
        };
        let msgs: Vec<Value> = rows
            .iter()
            .filter_map(|(_, j)| serde_json::from_str(j).ok())
            .collect();
        let last = rows.last().map(|r| r.0).unwrap_or(0);
        let body = json!({"link": l.id, "messages": msgs});
        match to_company(srv, &l.company, &l.company_url, "messages", &body).await {
            Ok(_) => {
                sent += rows.len();
                let i2 = id.clone();
                srv.with_store(move |s| {
                    s.conn().execute(
                        "DELETE FROM weld_gw_queue WHERE link = ?1 AND id <= ?2",
                        params![i2, last],
                    )?;
                    s.conn()
                        .execute("UPDATE weld_gw_links SET error = NULL WHERE id = ?1", [i2])?;
                    Ok(())
                })?;
            }
            Err(e) => {
                let msg = crate::forge::clip(&format!("{e:#}"), 300);
                let i2 = id.clone();
                srv.with_store(move |s| {
                    s.conn().execute(
                        "UPDATE weld_gw_queue SET tries = tries + 1,
                           next_try = ?2 + min(3600000, 2000 * (1 << min(tries, 11))), error = ?3
                         WHERE link = ?1",
                        params![i2, now_ms(), msg],
                    )?;
                    s.conn().execute(
                        "UPDATE weld_gw_links SET error = ?2 WHERE id = ?1",
                        params![i2, msg],
                    )?;
                    Ok(())
                })?;
            }
        }
    }
    Ok(sent)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut wake = WAKE.subscribe();
        loop {
            if let Err(e) = deliver(&srv).await {
                crate::report!("weld: {e:#}");
            }
            tokio::select! {
                _ = wake.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
        }
    });
}
