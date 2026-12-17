// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Weld (spec §15): a space of this company linked with a channel in
//! another company's Slack workspace, like Slack Connect across the two
//! platforms. Not the same-company Slack bridge (`crate::slack`), and never
//! a way to move a team off Slack.
//!
//! Two ends, which may be one server:
//!
//! - The **gateway** ([`gateway`]) hosts a Slack app (a Marketplace app
//!   such as "Smithy Weld", or any operator's own), holds each Slack team's
//!   install, answers Slack's events and the `/weld` command, and relays
//!   between the channel and the company's server. It keeps no message
//!   content beyond a short delivery queue.
//! - The **company** server ([`company`]) holds the WeldLink with the
//!   space: the invite, both approvals, the mapping between Slack messages
//!   and posts, and the policy (retention, Slack's free-plan history limit,
//!   the space's AI label).
//!
//! Between two servers every request is signed as federation's are (RFC
//! 9421, §14.3) and the peer's key is pinned; a company that is its own
//! gateway ("direct", with its own Slack app) calls the other end in
//! process instead.

pub mod company;
pub mod gateway;
pub mod routes;

use crate::Shared;
use anyhow::Result;
use blastfurnace_proto::weld::DIRECT;
use serde_json::Value;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS weld_gw_installs(
    team TEXT PRIMARY KEY,
    team_name TEXT NOT NULL,
    team_domain TEXT NOT NULL DEFAULT '',
    bot_user TEXT NOT NULL,
    bot_id TEXT NOT NULL DEFAULT '',
    secret TEXT NOT NULL,
    plan TEXT NOT NULL DEFAULT 'unknown',
    installed_by TEXT NOT NULL DEFAULT '',
    installed_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'installed'
);
CREATE TABLE IF NOT EXISTS weld_gw_links(
    id TEXT PRIMARY KEY,
    company TEXT NOT NULL,
    company_url TEXT NOT NULL DEFAULT '',
    company_key TEXT NOT NULL DEFAULT '',
    company_name TEXT NOT NULL,
    space_name TEXT NOT NULL,
    code_hash TEXT NOT NULL UNIQUE,
    team TEXT NOT NULL DEFAULT '',
    channel TEXT NOT NULL DEFAULT '',
    channel_name TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL,
    retention_days INTEGER NOT NULL,
    approved_by TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    error TEXT
);
CREATE INDEX IF NOT EXISTS weld_gw_links_channel ON weld_gw_links(team, channel, state);
CREATE TABLE IF NOT EXISTS weld_gw_queue(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    link TEXT NOT NULL,
    json TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    next_try INTEGER NOT NULL DEFAULT 0,
    error TEXT
);
CREATE TABLE IF NOT EXISTS weld_gw_seen(
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS weld_gw_states(
    state TEXT PRIMARY KEY,
    until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS weld_gw_users(
    team TEXT NOT NULL,
    user TEXT NOT NULL,
    name TEXT NOT NULL,
    admin INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY(team, user)
);
CREATE TABLE IF NOT EXISTS weld_links(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    gateway TEXT NOT NULL,
    gateway_url TEXT NOT NULL DEFAULT '',
    gateway_key TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL,
    company_name TEXT NOT NULL,
    team TEXT NOT NULL DEFAULT '',
    team_name TEXT NOT NULL DEFAULT '',
    team_domain TEXT NOT NULL DEFAULT '',
    channel TEXT NOT NULL DEFAULT '',
    channel_name TEXT NOT NULL DEFAULT '',
    approved_by TEXT NOT NULL DEFAULT '',
    product TEXT NOT NULL DEFAULT '',
    plan TEXT NOT NULL DEFAULT 'unknown',
    plan_override TEXT,
    retention_days INTEGER NOT NULL,
    code TEXT NOT NULL DEFAULT '',
    expires_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    accepted_by TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    error TEXT
);
CREATE INDEX IF NOT EXISTS weld_links_space ON weld_links(space, state);
CREATE TABLE IF NOT EXISTS weld_map(
    link TEXT NOT NULL,
    ts TEXT NOT NULL,
    post TEXT NOT NULL,
    comment TEXT,
    dir TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(link, ts)
);
CREATE INDEX IF NOT EXISTS weld_map_post ON weld_map(post);
CREATE INDEX IF NOT EXISTS weld_map_comment ON weld_map(comment);
CREATE TABLE IF NOT EXISTS weld_reactions(
    target TEXT NOT NULL,
    emoji TEXT NOT NULL,
    user TEXT NOT NULL,
    PRIMARY KEY(target, emoji, user)
);
"#;

/// The `weld` member of the well-known document, when this server is a
/// gateway.
pub fn well_known(srv: &crate::Server, s: &blastfurnace_engine::Store) -> Option<Value> {
    gateway::well_known(srv, s)
}

/// Company to gateway: in process when direct, else a signed request.
pub(crate) async fn to_gateway(
    srv: &Shared,
    gateway: &str,
    url: &str,
    op: &str,
    body: &Value,
) -> Result<Value> {
    if gateway == DIRECT {
        return gateway::handle(srv, DIRECT, op, body.clone()).await;
    }
    crate::federation::send(
        srv,
        url,
        "POST",
        &format!("/v1/weld/gateway/{op}"),
        Some(body),
    )
    .await
}

/// Gateway to company: in process when direct, else a signed request.
pub(crate) async fn to_company(
    srv: &Shared,
    company: &str,
    url: &str,
    op: &str,
    body: &Value,
) -> Result<Value> {
    if company == DIRECT {
        return company::handle(srv, DIRECT, op, body.clone()).await;
    }
    crate::federation::send(
        srv,
        url,
        "POST",
        &format!("/v1/weld/company/{op}"),
        Some(body),
    )
    .await
}

/// Start both ends' background work: the gateway's delivery queue, and
/// the company's outbound messages and retention sweeps.
pub fn spawn(srv: Shared) {
    gateway::spawn(srv.clone());
    company::spawn(srv);
}
