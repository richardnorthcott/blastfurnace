// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Weld's company end (spec §15, §15.3 to §15.6): the WeldLink with the space.
//!
//! A server admin (the Master Smith) makes an invite for a space through a
//! gateway (another server's Slack app, or this server's own for a direct
//! link) and gives its one-time code to the Slack workspace's admin. The
//! Slack admin runs `/weld connect <code>` in the channel; the gateway
//! tells this server which workspace and channel, and this server's admin
//! accepts after reading the other company's name and verified identity.
//! Then the channel's new messages become posts (and thread replies
//! comments) signed by @furnace with a `weld_message` card, and posts and
//! comments people write in the space go to the channel through the
//! gateway. Slack messages stay only for the link's retention, and never
//! past Slack's 90-day history on a free workspace.

use super::to_gateway;
use crate::federation;
use crate::slack::text;
use crate::{db, guard, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::federation::{normalize_domain, valid_domain, AiLabel};
use blastfurnace_proto::weld::{self as w, Approval, Inbound, Outbound, Plan, DIRECT};
use blastfurnace_proto::{new_id, now_ms, CommentKind, Event, Op, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const DAY_MS: i64 = 24 * 3600 * 1000;

// MARK: links

#[derive(Debug, Clone)]
pub(crate) struct Link {
    pub id: String,
    pub space: String,
    pub gateway: String,
    pub gateway_url: String,
    pub gateway_key: String,
    pub state: String,
    pub company_name: String,
    pub team: String,
    pub team_name: String,
    pub team_domain: String,
    pub channel: String,
    pub channel_name: String,
    pub approved_by: String,
    pub product: String,
    pub plan: Plan,
    pub plan_override: Option<Plan>,
    pub retention_days: u32,
    pub code: String,
    pub expires_at: i64,
    pub created_at: i64,
    pub accepted_by: Option<String>,
    pub error: Option<String>,
}

impl Link {
    /// The plan that sets the history limit: the admin's say, else Slack's.
    fn plan(&self) -> Plan {
        self.plan_override.unwrap_or(self.plan)
    }

    fn keep_days(&self) -> u32 {
        w::keep_days(self.retention_days, self.plan())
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

const COLS: &str = "id, space, gateway, gateway_url, gateway_key, state, company_name, team, team_name, team_domain, \
    channel, channel_name, approved_by, product, plan, plan_override, retention_days, code, expires_at, created_at, accepted_by, error";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Link> {
    Ok(Link {
        id: r.get(0)?,
        space: r.get(1)?,
        gateway: r.get(2)?,
        gateway_url: r.get(3)?,
        gateway_key: r.get(4)?,
        state: r.get(5)?,
        company_name: r.get(6)?,
        team: r.get(7)?,
        team_name: r.get(8)?,
        team_domain: r.get(9)?,
        channel: r.get(10)?,
        channel_name: r.get(11)?,
        approved_by: r.get(12)?,
        product: r.get(13)?,
        plan: plan_of(&r.get::<_, String>(14)?),
        plan_override: r.get::<_, Option<String>>(15)?.map(|p| plan_of(&p)),
        retention_days: r.get(16)?,
        code: r.get(17)?,
        expires_at: r.get(18)?,
        created_at: r.get(19)?,
        accepted_by: r.get(20)?,
        error: r.get(21)?,
    })
}

pub(crate) fn link(s: &Store, id: &str) -> Result<Option<Link>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM weld_links WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?)
}

fn links_where(s: &Store, cond: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Link>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {COLS} FROM weld_links WHERE {cond} ORDER BY created_at"
    ))?;
    let v = q.query_map(p, row)?.collect::<Result<_, _>>()?;
    Ok(v)
}

fn set_state(s: &Store, id: &str, state: &str, error: Option<&str>) -> Result<()> {
    s.conn().execute(
        "UPDATE weld_links SET state = ?2, error = ?3, updated_at = ?4 WHERE id = ?1",
        params![id, state, error, now_ms()],
    )?;
    Ok(())
}

/// Whether a space is welded to a Slack channel now.
pub fn is_welded(s: &Store, space: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM weld_links WHERE space = ?1 AND state = 'active')",
        [space],
        |r| r.get(0),
    )?)
}

fn space_name(s: &Store, space: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?)
}

/// The verification code, as the gateway computes it too.
fn verify_code(s: &Store, l: &Link) -> Result<String> {
    let me = federation::key(s)?.public().to_b64();
    let gw = if l.gateway == DIRECT {
        String::new()
    } else {
        l.gateway_key.clone()
    };
    Ok(w::verification_code(&l.id, &me, &gw, &l.team, &l.channel))
}

pub(crate) fn link_json(s: &Store, l: &Link) -> Result<Value> {
    let count = |dir: &str| -> Result<i64> {
        Ok(s.conn().query_row(
            "SELECT count(*) FROM weld_map WHERE link = ?1 AND dir = ?2",
            params![l.id, dir],
            |r| r.get(0),
        )?)
    };
    Ok(json!({
        "id": l.id, "space": l.space, "space_name": space_name(s, &l.space)?,
        "gateway": l.gateway, "state": l.state, "company_name": l.company_name,
        "team": l.team, "team_name": l.team_name, "team_domain": l.team_domain,
        "channel": l.channel, "channel_name": l.channel_name, "approved_by": l.approved_by,
        "product": l.product, "plan": plan_str(l.plan),
        "slack_plan": l.plan_override.map(plan_str),
        "retention_days": l.retention_days, "keep_days": l.keep_days(),
        "ai": guard::space_ai(s, &l.space),
        "code": if l.team.is_empty() { Value::Null } else { json!(verify_code(s, l)?) },
        // The invite code, while it can still be used (only server admins
        // get it; `links` removes it for others).
        "invite_code": if l.state == "invited" && !l.code.is_empty() { json!(l.code) } else { Value::Null },
        "expires_at": l.expires_at, "created_at": l.created_at,
        "accepted_by": l.accepted_by, "error": l.error,
        "messages_in": count("in")?, "messages_out": count("out")?,
    }))
}

fn company_name(srv: &crate::Server, s: &Store) -> String {
    s.meta_get("weld_company_name")
        .ok()
        .flatten()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| srv.config.name.clone())
}

// MARK: invite, accept, decline, disconnect

#[derive(Debug, Deserialize)]
pub struct InviteReq {
    pub space: String,
    /// A gateway's domain, or `direct` for this server's own Slack app.
    #[serde(default)]
    pub gateway: Option<String>,
    /// How the company is named in Slack (kept for next time).
    #[serde(default)]
    pub company_name: Option<String>,
    #[serde(default)]
    pub retention_days: Option<u32>,
    #[serde(default)]
    pub days: Option<i64>,
}

pub async fn invite(srv: &Shared, actor: &str, req: &InviteReq) -> Result<Value> {
    let (a, sp) = (actor.to_string(), req.space.clone());
    let cname = req
        .company_name
        .as_deref()
        .map(str::trim)
        .map(str::to_string);
    let retention = req.retention_days.unwrap_or(w::DEFAULT_RETENTION_DAYS);
    ensure!(
        (1..=w::MAX_RETENTION_DAYS).contains(&retention),
        "invalid: retention_days is 1 to {}",
        w::MAX_RETENTION_DAYS
    );
    let days = req.days.unwrap_or(w::INVITE_DAYS);
    ensure!(
        (1..=w::MAX_INVITE_DAYS).contains(&days),
        "invalid: days is 1 to {}",
        w::MAX_INVITE_DAYS
    );
    let (name, space_name, fed, local_gw) = srv.with_store(|s| {
        ensure!(
            db::is_admin(s, &a)?,
            "forbidden: server admins weld spaces to Slack"
        );
        let sn = space_name(s, &sp)?.context("not found: no such space")?;
        ensure!(
            federation::replica_link(s, &sp)?.is_none(),
            "invalid: this space is hosted by another company's server; weld it there"
        );
        ensure!(
            s.role(&sp, &srv.bot.account)?.is_some(),
            "add @furnace to the space as an agent first; it signs the Slack side's messages"
        );
        if let Some(n) = &cname {
            ensure!(
                !n.is_empty() && n.len() <= 120,
                "invalid: company_name is 1 to 120 characters"
            );
            s.meta_set("weld_company_name", n)?;
        }
        Ok((
            company_name(srv, s),
            sn,
            federation::settings(s),
            super::gateway::settings(s).enabled,
        ))
    })?;
    let want = req
        .gateway
        .as_deref()
        .map(normalize_domain)
        .filter(|g| !g.is_empty());
    let gw = match want.as_deref() {
        None | Some("direct" | "self") => {
            ensure!(
                local_gw,
                "invalid: say which gateway (its domain), or turn on this server's own Weld gateway for a direct link"
            );
            DIRECT.to_string()
        }
        Some(d) if fed.enabled && d == fed.domain => {
            ensure!(local_gw, "invalid: this server's Weld gateway is off");
            DIRECT.to_string()
        }
        Some(d) => {
            ensure!(valid_domain(d), "invalid: {d} isn't a domain");
            ensure!(
                fed.enabled && valid_domain(&fed.domain),
                "invalid: a gateway on another server needs federation on here (federation_settings), so it can check who we are"
            );
            d.to_string()
        }
    };
    let (url, key) = if gw == DIRECT {
        (String::new(), String::new())
    } else {
        let p = federation::discover(srv, &gw).await?;
        let p2 = p.clone();
        srv.with_store(move |s| federation::pin(s, &p2))?;
        let p = srv
            .with_store(|s| federation::pinned(s, &gw))?
            .context("the gateway's key wasn't pinned")?;
        (p.url, p.key)
    };
    let id = new_id("wl");
    let code = w::new_code();
    let now = now_ms();
    let inv = w::Invite {
        v: 1,
        id: id.clone(),
        company: if gw == DIRECT {
            DIRECT.to_string()
        } else {
            fed.domain.clone()
        },
        company_name: name.clone(),
        space_name: space_name.clone(),
        code_hash: w::code_hash(&code),
        retention_days: retention,
        created_at: now,
        expires_at: now + days * DAY_MS,
    };
    let (i2, sp, gw2, u2, k2, n2, a2) = (
        id.clone(),
        req.space.clone(),
        gw.clone(),
        url.clone(),
        key.clone(),
        name.clone(),
        actor.to_string(),
    );
    srv.with_store(move |s| {
        s.conn().execute(
            "INSERT INTO weld_links(id, space, gateway, gateway_url, gateway_key, state, company_name, retention_days,
               expires_at, created_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'invited', ?6, ?7, ?8, ?9, ?10, ?10)",
            params![i2, sp, gw2, u2, k2, n2, retention, inv.expires_at, a2, now],
        )?;
        db::audit(s, &a2, "weld_invite", &format!("{i2} {sp} via {gw2}"))?;
        Ok(())
    })?;
    let out = to_gateway(srv, &gw, &url, "invites", &serde_json::to_value(&inv)?).await;
    let out = match out {
        Ok(v) => v,
        Err(e) => {
            let i2 = id.clone();
            srv.with_store(move |s| {
                s.conn()
                    .execute("DELETE FROM weld_links WHERE id = ?1", [i2])?;
                Ok(())
            })?;
            bail!("the gateway refused the invite: {e}");
        }
    };
    let app = out["app_name"]
        .as_str()
        .unwrap_or("the Weld app")
        .to_string();
    Ok(json!({
        "link": id, "state": "invited", "gateway": gw, "space": req.space,
        "code": code, "expires_at": inv.expires_at,
        "app_name": app, "install": out["install"],
        "how": format!(
            "Give this code to the Slack workspace's admin. They install {app} (install link above) if it isn't yet, add it to the channel, and run /weld connect {code} there. Then accept here with weld_accept."
        ),
    }))
}

pub fn requests(s: &Store, actor: &str) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins answer weld requests"
    );
    let v = links_where(s, "state = 'pending'", &[])?
        .iter()
        .map(|l| link_json(s, l))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"requests": v}))
}

#[derive(Debug, Default, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub retention_days: Option<u32>,
    /// `free` or `paid`: overrides what Slack said about the workspace.
    #[serde(default)]
    pub slack_plan: Option<String>,
    /// The space's AI label: `allowed`, `local_only` or `not_allowed`.
    #[serde(default)]
    pub ai: Option<AiLabel>,
}

fn apply_settings(s: &Store, l: &Link, b: &Settings) -> Result<()> {
    if let Some(d) = b.retention_days {
        ensure!(
            (1..=w::MAX_RETENTION_DAYS).contains(&d),
            "invalid: retention_days is 1 to {}",
            w::MAX_RETENTION_DAYS
        );
        s.conn().execute(
            "UPDATE weld_links SET retention_days = ?2 WHERE id = ?1",
            params![l.id, d],
        )?;
    }
    if let Some(p) = &b.slack_plan {
        let p = match p.as_str() {
            "free" => Some("free"),
            "paid" => Some("paid"),
            "" | "auto" => None,
            _ => bail!("invalid: slack_plan is free, paid or auto"),
        };
        s.conn().execute(
            "UPDATE weld_links SET plan_override = ?2 WHERE id = ?1",
            params![l.id, p],
        )?;
    }
    if let Some(a) = b.ai {
        guard::set_space_ai(s, &l.space, a)?;
    }
    Ok(())
}

pub async fn accept(srv: &Shared, actor: &str, id: &str, b: &Settings) -> Result<Value> {
    let (a, i2) = (actor.to_string(), id.to_string());
    let l = srv.with_store(|s| {
        ensure!(
            db::is_admin(s, &a)?,
            "forbidden: server admins answer weld requests"
        );
        let l = link(s, &i2)?.context("not found: no such weld request")?;
        ensure!(
            l.state == "pending",
            "invalid: this link is {}; it needs the Slack admin's approval first",
            l.state
        );
        apply_settings(s, &l, b)?;
        // Welded spaces default to no cloud AI.
        if b.ai.is_none() && !guard::has_space_ai(s, &l.space)? {
            guard::set_space_ai(s, &l.space, AiLabel::LocalOnly)?;
        }
        link(s, &i2)?.context("gone")
    })?;
    let body = json!({"link": l.id, "retention_days": l.retention_days});
    to_gateway(srv, &l.gateway, &l.gateway_url, "accept", &body).await?;
    let (a, i2) = (actor.to_string(), id.to_string());
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE weld_links SET state = 'active', accepted_by = ?2, error = NULL, updated_at = ?3 WHERE id = ?1",
            params![i2, a, now_ms()],
        )?;
        db::audit(s, &a, "weld_accept", &i2)?;
        link_json(s, &link(s, &i2)?.context("gone")?)
    })
}

pub async fn decline(srv: &Shared, actor: &str, id: &str) -> Result<Value> {
    end(srv, actor, id, "declined").await
}

pub async fn disconnect(srv: &Shared, actor: &str, id: &str) -> Result<Value> {
    end(srv, actor, id, "disconnected").await
}

async fn end(srv: &Shared, actor: &str, id: &str, state: &str) -> Result<Value> {
    let (a, i2, st) = (actor.to_string(), id.to_string(), state.to_string());
    let l = srv.with_store(|s| {
        let l = link(s, &i2)?.context("not found: no such weld link")?;
        let space_admin = matches!(s.role(&l.space, &a)?.as_deref(), Some("owner" | "admin"));
        ensure!(
            db::is_admin(s, &a)? || (st == "disconnected" && space_admin),
            "forbidden: server admins (or the space's admins) end a weld"
        );
        ensure!(
            matches!(l.state.as_str(), "invited" | "pending" | "active"),
            "invalid: this link is already {}",
            l.state
        );
        set_state(s, &i2, &st, None)?;
        db::audit(s, &a, &format!("weld_{st}"), &i2)?;
        Ok(l)
    })?;
    let body = json!({"link": l.id, "state": state});
    if let Err(e) = to_gateway(srv, &l.gateway, &l.gateway_url, "link", &body).await {
        let (i2, m) = (id.to_string(), crate::forge::clip(&format!("{e:#}"), 300));
        srv.with_store(move |s| {
            s.conn().execute(
                "UPDATE weld_links SET error = ?2 WHERE id = ?1",
                params![i2, format!("the gateway wasn't told: {m}")],
            )?;
            Ok(())
        })?;
    }
    let i2 = id.to_string();
    srv.with_store(move |s| link_json(s, &link(s, &i2)?.context("gone")?))
}

pub fn update(srv: &crate::Server, actor: &str, id: &str, b: &Settings) -> Result<Value> {
    let out = srv.with_store(|s| {
        ensure!(
            db::is_admin(s, actor)?,
            "forbidden: server admins change a weld"
        );
        let l = link(s, id)?.context("not found: no such weld link")?;
        apply_settings(s, &l, b)?;
        link_json(s, &link(s, id)?.context("gone")?)
    })?;
    sweep(srv)?;
    Ok(out)
}

pub fn links(s: &Store, actor: &str, space: Option<&str>) -> Result<Value> {
    let admin = db::is_admin(s, actor)?;
    let all = match space {
        Some(sp) => links_where(s, "space = ?1", &[&sp])?,
        None => links_where(s, "1", &[])?,
    };
    let mut out = vec![];
    for l in all {
        if admin || s.role(&l.space, actor)?.is_some() {
            let mut v = link_json(s, &l)?;
            if !admin {
                v["invite_code"] = Value::Null;
            }
            out.push(v);
        }
    }
    Ok(json!(out))
}

pub fn status(srv: &crate::Server, s: &Store, actor: &str) -> Result<Value> {
    let g = super::gateway::settings(s);
    let f = federation::settings(s);
    let count = |st: &str| -> Result<i64> {
        Ok(s.conn().query_row(
            "SELECT count(*) FROM weld_links WHERE state = ?1",
            [st],
            |r| r.get(0),
        )?)
    };
    Ok(json!({
        "admin": db::is_admin(s, actor)?,
        "company_name": company_name(srv, s),
        "domain": if f.enabled { json!(f.domain) } else { Value::Null },
        "gateway": {"enabled": g.enabled, "product": g.product, "app_name": g.app_name},
        "active": count("active")?, "pending_requests": count("pending")?, "invited": count("invited")?,
    }))
}

// MARK: requests from the gateway

/// One request from the gateway (signed, or in process when direct):
/// `approve`, `messages` or `link`.
pub async fn handle(srv: &Shared, from: &str, op: &str, body: Value) -> Result<Value> {
    match op {
        "approve" => {
            let a: Approval = serde_json::from_value(body).map_err(|e| anyhow!("invalid: {e}"))?;
            a.check()?;
            let f = from.to_string();
            srv.with_store(move |s| {
                let l = link(s, &a.link)?.context("not found: no such weld link")?;
                ensure!(l.gateway == f, "not found: no such weld link");
                ensure!(
                    l.state == "invited",
                    "forbidden: this invite was already used"
                );
                if l.expires_at < now_ms() {
                    set_state(s, &l.id, "expired", None)?;
                    bail!("forbidden: the invite has expired");
                }
                s.conn().execute(
                    "UPDATE weld_links SET state = 'pending', team = ?2, team_name = ?3, team_domain = ?4, channel = ?5,
                       channel_name = ?6, approved_by = ?7, plan = ?8, product = ?9, updated_at = ?10 WHERE id = ?1",
                    params![l.id, a.team, a.team_name, a.team_domain, a.channel, a.channel_name,
                        a.approved_by, plan_str(a.plan), a.product, now_ms()],
                )?;
                let l = link(s, &l.id)?.context("gone")?;
                Ok(json!({"ok": true, "state": "pending", "code": verify_code(s, &l)?}))
            })
        }
        "messages" => {
            let id = body["link"].as_str().unwrap_or("").to_string();
            let msgs: Vec<Inbound> = serde_json::from_value(body["messages"].clone())
                .map_err(|e| anyhow!("invalid: {e}"))?;
            ensure!(msgs.len() <= w::MAX_BATCH, "invalid: too many messages");
            for m in &msgs {
                m.check()?;
            }
            let (f, srv2) = (from.to_string(), srv.clone());
            let n = crate::blocking(move || {
                srv2.with_store(|s| {
                    let l = link(s, &id)?.context("not found: no such weld link")?;
                    ensure!(l.gateway == f, "not found: no such weld link");
                    ensure!(l.state == "active", "forbidden: this weld isn't active");
                    let mut n = 0;
                    for m in &msgs {
                        if file(s, &srv2.bot, &l, m)? {
                            n += 1;
                        }
                    }
                    Ok(n)
                })
            })
            .await
            .map_err(|e| anyhow!(e.1))?;
            if n > 0 {
                srv.notify_pub();
            }
            Ok(json!({"applied": n}))
        }
        "link" => {
            let id = body["link"].as_str().unwrap_or("").to_string();
            let state = body["state"].as_str().unwrap_or("");
            ensure!(
                matches!(state, "disconnected" | "declined"),
                "invalid: state is disconnected or declined"
            );
            let reason = body["reason"].as_str().map(|r| crate::forge::clip(r, 200));
            let (f, st) = (from.to_string(), state.to_string());
            srv.with_store(move |s| {
                let l = link(s, &id)?.context("not found: no such weld link")?;
                ensure!(l.gateway == f, "not found: no such weld link");
                if matches!(l.state.as_str(), "invited" | "pending" | "active") {
                    set_state(s, &id, &st, reason.as_deref())?;
                    db::audit(
                        s,
                        "-",
                        &format!("weld_{st}"),
                        &format!("{id} by the Slack side"),
                    )?;
                }
                Ok(json!({"ok": true}))
            })
        }
        _ => bail!("not found"),
    }
}

// MARK: filing what came from Slack

fn apply(s: &mut Store, bot: &db::Bot, space: &str, op: Op) -> Result<()> {
    let ev = Event::new(space, &bot.account, &bot.key.public().id(), op).sign(&bot.key);
    s.host_apply(&ev)?;
    Ok(())
}

/// A Slack message already here: (post, comment, dir).
fn mapped(s: &Store, link: &str, ts: &str) -> Result<Option<(String, Option<String>, String)>> {
    Ok(s.conn()
        .query_row(
            "SELECT m.post, m.comment, m.dir FROM weld_map m JOIN posts p ON p.id = m.post AND p.deleted = 0
             WHERE m.link = ?1 AND m.ts = ?2",
            params![link, ts],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

fn map(
    s: &Store,
    link: &str,
    ts: &str,
    post: &str,
    comment: Option<&str>,
    dir: &str,
    at: i64,
) -> Result<()> {
    s.conn().execute(
        "INSERT OR REPLACE INTO weld_map(link, ts, post, comment, dir, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![link, ts, post, comment, dir, at],
    )?;
    Ok(())
}

/// Files one thing from the channel; answers whether anything changed.
/// Messages older than what the space may show are left out.
fn file(s: &mut Store, bot: &db::Bot, l: &Link, m: &Inbound) -> Result<bool> {
    let cutoff = w::cutoff_ms(l.retention_days, l.plan(), now_ms());
    let at = w::ts_ms(m.ts()).context("invalid: bad ts")?;
    match m {
        Inbound::Message {
            ts,
            thread_ts,
            name,
            text: t,
            permalink,
            ..
        } => {
            if at < cutoff || mapped(s, &l.id, ts)?.is_some() {
                return Ok(false);
            }
            let body = guard::inbound(s, t);
            let body = if body.trim().is_empty() {
                "(no text)".to_string()
            } else {
                crate::forge::clip(&body, 60_000)
            };
            let card = w::card(&w::CardInfo {
                name,
                workspace: &l.team_name,
                channel_name: &l.channel_name,
                permalink,
            });
            let root = match thread_ts {
                Some(t) => mapped(s, &l.id, t)?,
                None => None,
            };
            match root {
                Some((post, _, _)) => {
                    let c = new_id("c");
                    apply(
                        s,
                        bot,
                        &l.space,
                        Op::CommentCreate {
                            comment: c.clone(),
                            post: post.clone(),
                            parent: None,
                            body,
                            comment_kind: CommentKind::Comment,
                            anchor: None,
                            card: Some(card),
                        },
                    )?;
                    map(s, &l.id, ts, &post, Some(&c), "in", at)?;
                }
                None => {
                    let mut title = text::title_of(&guard::inbound(s, t));
                    if title.is_empty() {
                        title = format!("{name} in #{}", l.channel_name);
                    }
                    let p = new_id("p");
                    apply(
                        s,
                        bot,
                        &l.space,
                        Op::PostCreate {
                            post: p.clone(),
                            title: crate::forge::clip(&title, 290),
                            body,
                            post_type: PostType::Discussion,
                            no_bump: false,
                            card: Some(card),
                        },
                    )?;
                    map(s, &l.id, ts, &p, None, "in", at)?;
                }
            }
            Ok(true)
        }
        Inbound::Edit { ts, text: t, .. } => {
            let Some((post, comment, dir)) = mapped(s, &l.id, ts)? else {
                return Ok(false);
            };
            if dir != "in" {
                return Ok(false);
            }
            let body = guard::inbound(s, t);
            let body = if body.trim().is_empty() {
                "(no text)".to_string()
            } else {
                crate::forge::clip(&body, 60_000)
            };
            match comment {
                Some(c) => apply(s, bot, &l.space, Op::CommentEdit { comment: c, body })?,
                None => {
                    let title = text::title_of(&body);
                    apply(
                        s,
                        bot,
                        &l.space,
                        Op::PostEdit {
                            post,
                            title: (!title.is_empty()).then(|| crate::forge::clip(&title, 290)),
                            body: Some(body),
                            card: None,
                        },
                    )?
                }
            }
            Ok(true)
        }
        Inbound::Delete { ts } => {
            let Some((post, comment, dir)) = mapped(s, &l.id, ts)? else {
                return Ok(false);
            };
            s.conn().execute(
                "DELETE FROM weld_map WHERE link = ?1 AND ts = ?2",
                params![l.id, ts],
            )?;
            if dir == "in" {
                // The other company deleted it: it goes here too.
                apply(
                    s,
                    bot,
                    &l.space,
                    Op::Delete {
                        target: comment.unwrap_or(post),
                    },
                )?;
            } else {
                apply(
                    s,
                    bot,
                    &l.space,
                    Op::CommentCreate {
                        comment: new_id("c"),
                        post,
                        parent: comment,
                        body: format!("Its copy in #{} (Slack) was deleted there.", l.channel_name),
                        comment_kind: CommentKind::System,
                        anchor: None,
                        card: None,
                    },
                )?;
            }
            Ok(true)
        }
        Inbound::Reaction {
            ts,
            user,
            emoji,
            on,
        } => {
            let Some((post, comment, _)) = mapped(s, &l.id, ts)? else {
                return Ok(false);
            };
            let target = comment.unwrap_or(post);
            let who = format!("{}:{user}", l.team);
            let changed = if *on {
                s.conn().execute(
                    "INSERT OR IGNORE INTO weld_reactions(target, emoji, user) VALUES (?1, ?2, ?3)",
                    params![target, emoji, who],
                )?
            } else {
                s.conn().execute(
                    "DELETE FROM weld_reactions WHERE target = ?1 AND emoji = ?2 AND user = ?3",
                    params![target, emoji, who],
                )?
            };
            let left: i64 = s.conn().query_row(
                "SELECT count(*) FROM weld_reactions WHERE target = ?1 AND emoji = ?2",
                params![target, emoji],
                |r| r.get(0),
            )?;
            if changed == 1 && ((*on && left == 1) || (!*on && left == 0)) {
                apply(
                    s,
                    bot,
                    &l.space,
                    Op::React {
                        target,
                        emoji: emoji.clone(),
                        on: *on,
                    },
                )?;
                return Ok(true);
            }
            Ok(false)
        }
    }
}

// MARK: retention

/// Removes the other company's messages older than each link allows (its
/// retention, and Slack's free-plan history), also after a disconnect.
pub fn sweep(srv: &crate::Server) -> Result<usize> {
    srv.with_store(|s| {
        let now = now_ms();
        s.conn().execute(
            "UPDATE weld_links SET state = 'expired', updated_at = ?1 WHERE state = 'invited' AND expires_at < ?1",
            [now],
        )?;
        let mut n = 0;
        for l in links_where(s, "1", &[])? {
            let cutoff = w::cutoff_ms(l.retention_days, l.plan(), now);
            let old: Vec<(String, String, Option<String>)> = s
                .conn()
                .prepare(
                    "SELECT ts, post, comment FROM weld_map WHERE link = ?1 AND dir = 'in' AND at < ?2 ORDER BY at DESC",
                )?
                .query_map(params![l.id, cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?;
            for (ts, post, comment) in old {
                let target = comment.unwrap_or(post);
                let live: bool = s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM posts WHERE id = ?1 AND deleted = 0)
                         OR EXISTS(SELECT 1 FROM comments WHERE id = ?1 AND deleted = 0)",
                    [&target],
                    |r| r.get(0),
                )?;
                if live {
                    match apply(s, &srv.bot, &l.space, Op::Delete { target: target.clone() }) {
                        Ok(()) => n += 1,
                        Err(e) => crate::report!("weld: couldn't remove {target}: {e:#}"),
                    }
                }
                s.conn().execute(
                    "DELETE FROM weld_map WHERE link = ?1 AND ts = ?2",
                    params![l.id, ts],
                )?;
                s.conn()
                    .execute("DELETE FROM weld_reactions WHERE target = ?1", [&target])?;
            }
        }
        Ok(n)
    })
    .inspect(|n| {
        if *n > 0 {
            srv.notify_pub();
        }
    })
}

// MARK: sending to Slack

fn name_of(s: &Store, account: &str) -> Result<String> {
    Ok(s.account(account)?
        .map(|a| a.name)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Someone".into()))
}

/// Markdown going to Slack: secrets redacted, then mrkdwn.
fn out_text(s: &Store, md: &str) -> String {
    crate::forge::clip(
        &text::to_slack(&guard::outbound(s, md), &HashMap::new()),
        3_700,
    )
}

/// Where a post is in a link's channel: its message's ts.
fn root_ts(s: &Store, link: &str, post: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT ts FROM weld_map WHERE link = ?1 AND post = ?2 AND comment IS NULL",
            params![link, post],
            |r| r.get(0),
        )
        .optional()?)
}

async fn send(srv: &Shared, l: &Link, o: &Outbound) -> Result<Value> {
    to_gateway(
        srv,
        &l.gateway,
        &l.gateway_url,
        "send",
        &serde_json::to_value(o)?,
    )
    .await
}

/// A post written here goes to the channel. Posts by @furnace (what came
/// from Slack, or another connector) stay here.
async fn send_post(srv: &Shared, l: &Link, post: &str) -> Result<Option<String>> {
    let (lid, p) = (l.id.clone(), post.to_string());
    let bot = srv.bot.account.clone();
    let plan = srv.with_store(move |s| {
        if let Some(ts) = root_ts(s, &lid, &p)? {
            return Ok(Err(ts));
        }
        let row: Option<(String, String, String, bool)> = s
            .conn()
            .query_row(
                "SELECT title, body, author, deleted FROM posts WHERE id = ?1",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((title, body, author, false)) = row else {
            return Ok(Ok(None));
        };
        if author == bot {
            return Ok(Ok(None));
        }
        let md = if body.trim().is_empty() {
            format!("**{title}**")
        } else {
            format!("**{title}**\n{body}")
        };
        Ok(Ok(Some((out_text(s, &md), name_of(s, &author)?))))
    })?;
    let (text, name) = match plan {
        Err(ts) => return Ok(Some(ts)),
        Ok(None) => return Ok(None),
        Ok(Some(x)) => x,
    };
    let v = send(
        srv,
        l,
        &Outbound::Post {
            link: l.id.clone(),
            name,
            text,
            thread_ts: None,
        },
    )
    .await?;
    let ts = v["ts"]
        .as_str()
        .context("the gateway gave no ts")?
        .to_string();
    let (lid, p, t2) = (l.id.clone(), post.to_string(), ts.clone());
    srv.with_store(move |s| map(s, &lid, &t2, &p, None, "out", now_ms()))?;
    Ok(Some(ts))
}

/// A comment goes to its post's thread; nested replies say who they
/// answer. A post this channel hasn't seen goes first, unless it came from
/// elsewhere (another channel, a connector).
async fn send_comment(
    srv: &Shared,
    l: &Link,
    post: &str,
    comment: &str,
    parent: Option<&str>,
) -> Result<()> {
    let (lid, c) = (l.id.clone(), comment.to_string());
    let sent = srv.with_store(move |s| {
        Ok(s.conn()
            .query_row(
                "SELECT 1 FROM weld_map WHERE link = ?1 AND comment = ?2",
                params![lid, c],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    })?;
    if sent {
        return Ok(());
    }
    let Some(root) = send_post(srv, l, post).await? else {
        return Ok(());
    };
    let (c, par, bot) = (
        comment.to_string(),
        parent.map(str::to_string),
        srv.bot.account.clone(),
    );
    let plan = srv.with_store(move |s| {
        let row: Option<(String, String, i64)> = s
            .conn()
            .query_row(
                "SELECT body, author, deleted FROM comments WHERE id = ?1",
                [&c],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((body, author, 0)) = row else {
            return Ok(None);
        };
        if author == bot {
            return Ok(None);
        }
        let mut md = body;
        if let Some(p) = par {
            let who: Option<String> = s
                .conn()
                .query_row("SELECT author FROM comments WHERE id = ?1", [&p], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(w) = who {
                md = format!("_replying to {}:_\n{md}", name_of(s, &w)?);
            }
        }
        Ok(Some((out_text(s, &md), name_of(s, &author)?)))
    })?;
    let Some((text, name)) = plan else {
        return Ok(());
    };
    let v = send(
        srv,
        l,
        &Outbound::Post {
            link: l.id.clone(),
            name,
            text,
            thread_ts: Some(root),
        },
    )
    .await?;
    let ts = v["ts"]
        .as_str()
        .context("the gateway gave no ts")?
        .to_string();
    let (lid, p, c) = (l.id.clone(), post.to_string(), comment.to_string());
    srv.with_store(move |s| map(s, &lid, &ts, &p, Some(&c), "out", now_ms()))
}

/// Our messages in Slack for a post or comment: (link, ts).
fn ours(s: &Store, target: &str) -> Result<Vec<(String, String)>> {
    let mut q = s.conn().prepare(
        "SELECT link, ts FROM weld_map WHERE dir = 'out' AND ((comment IS NULL AND post = ?1) OR comment = ?1)",
    )?;
    let v = q
        .query_map([target], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

async fn send_edit(srv: &Shared, target: &str, is_post: bool) -> Result<()> {
    let t = target.to_string();
    let plan = srv.with_store(move |s| {
        let mut out = vec![];
        for (lid, ts) in ours(s, &t)? {
            let Some(l) = link(s, &lid)?.filter(|l| l.state == "active") else {
                continue;
            };
            let row: Option<(String, String)> = if is_post {
                s.conn()
                    .query_row(
                        "SELECT '**' || title || '**' || char(10) || body, author FROM posts WHERE id = ?1 AND deleted = 0",
                        [&t],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
            } else {
                s.conn()
                    .query_row(
                        "SELECT body, author FROM comments WHERE id = ?1 AND deleted = 0",
                        [&t],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
            };
            if let Some((md, author)) = row {
                out.push((l, ts, out_text(s, &md), name_of(s, &author)?));
            }
        }
        Ok(out)
    })?;
    for (l, ts, text, name) in plan {
        send(
            srv,
            &l,
            &Outbound::Edit {
                link: l.id.clone(),
                ts,
                name,
                text,
            },
        )
        .await?;
    }
    Ok(())
}

async fn send_delete(srv: &Shared, target: &str) -> Result<()> {
    let t = target.to_string();
    let plan = srv.with_store(move |s| {
        let mut out = vec![];
        for (lid, ts) in ours(s, &t)? {
            s.conn().execute(
                "DELETE FROM weld_map WHERE link = ?1 AND ts = ?2",
                params![lid, ts],
            )?;
            if let Some(l) = link(s, &lid)?.filter(|l| l.state == "active") {
                out.push((l, ts));
            }
        }
        Ok(out)
    })?;
    for (l, ts) in plan {
        send(
            srv,
            &l,
            &Outbound::Delete {
                link: l.id.clone(),
                ts,
            },
        )
        .await?;
    }
    Ok(())
}

async fn send_op(srv: &Shared, space: &str, op: &Op) -> Result<()> {
    let sp = space.to_string();
    let active =
        srv.with_store(move |s| links_where(s, "space = ?1 AND state = 'active'", &[&sp]))?;
    match op {
        Op::PostCreate { post, .. } => {
            for l in &active {
                send_post(srv, l, post).await?;
            }
            Ok(())
        }
        Op::CommentCreate {
            comment,
            post,
            parent,
            comment_kind,
            ..
        } if !matches!(comment_kind, CommentKind::System | CommentKind::Moved) => {
            for l in &active {
                send_comment(srv, l, post, comment, parent.as_deref()).await?;
            }
            Ok(())
        }
        Op::PostEdit {
            post, title, body, ..
        } if title.is_some() || body.is_some() => send_edit(srv, post, true).await,
        Op::CommentEdit { comment, .. } => send_edit(srv, comment, false).await,
        Op::Delete { target } => send_delete(srv, target).await,
        _ => Ok(()),
    }
}

/// Sends what people wrote in welded spaces since `from`; answers how far
/// it got.
async fn outbound(srv: &Shared, from: i64) -> Result<i64> {
    let (rows, last) = srv.with_store(|s| {
        let last = s.last_seq()?;
        let mut q = s.conn().prepare(
            "SELECT seq, space, author, json FROM events
             WHERE seq > ?1 AND seq <= ?2 AND space IN (SELECT space FROM weld_links WHERE state = 'active')
             ORDER BY seq LIMIT 200",
        )?;
        let rows: Vec<(i64, String, String, String)> = q
            .query_map(params![from, last], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok((rows, last))
    })?;
    let upto = if rows.len() == 200 {
        rows.last().map(|r| r.0).unwrap_or(last)
    } else {
        last
    };
    for (seq, space, author, j) in rows {
        if author == srv.bot.account {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&j) else {
            continue;
        };
        let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
            continue;
        };
        if let Err(e) = send_op(srv, &space, &op).await {
            crate::report!("weld: event {seq} didn't reach Slack: {e:#}");
            let (sp, msg) = (space.clone(), crate::forge::clip(&format!("{e:#}"), 300));
            let _ = srv.with_store(move |s| {
                s.conn().execute(
                    "UPDATE weld_links SET error = ?2 WHERE space = ?1 AND state = 'active'",
                    params![sp, msg],
                )?;
                Ok(())
            });
        }
    }
    Ok(upto)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.stir.subscribe();
        let start = srv.with_store(|s| s.last_seq()).unwrap_or(0);
        let mut from = srv
            .with_store(|s| {
                Ok(s.meta_get("weld_seq")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(start))
            })
            .unwrap_or(start);
        let mut swept = Instant::now() - Duration::from_secs(3600);
        loop {
            if swept.elapsed() >= Duration::from_secs(600) {
                swept = Instant::now();
                let s2 = srv.clone();
                match tokio::task::spawn_blocking(move || sweep(&s2)).await {
                    Ok(Err(e)) => crate::report!("weld: {e:#}"),
                    Err(e) => crate::report!("weld: {e}"),
                    _ => {}
                }
            }
            match outbound(&srv, from).await {
                Ok(upto) => {
                    if upto != from {
                        from = upto;
                        let _ = srv.with_store(|s| s.meta_set("weld_seq", &from.to_string()));
                        continue;
                    }
                }
                Err(e) => crate::report!("weld: {e:#}"),
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans() {
        assert_eq!(plan_of("free"), Plan::Free);
        assert_eq!(plan_of("paid"), Plan::Paid);
        assert_eq!(plan_of("nonsense"), Plan::Unknown);
        assert_eq!(plan_str(Plan::Free), "free");
    }
}
