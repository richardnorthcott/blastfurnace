// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Community spaces and bot apps (features `community`, `apps`,
//! `apps.commands`, `apps.queue`): the client actions. The server does
//! most of the work; the client signs what only a member may sign (adding
//! @furnace to a community space, adding an app's bot to a space) and
//! makes an account from a join link when there is none.

use crate::Client;
use anyhow::{bail, Context, Result};
use blastfurnace_proto::{Op, Role};
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(30);

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.is_empty())
        .with_context(|| format!("{k} is required"))
}

fn enc(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The request without `action` and the keys the route takes in its path.
fn body(r: &Value, drop: &[&str]) -> Value {
    let mut b = r.clone();
    if let Some(o) = b.as_object_mut() {
        o.remove("action");
        for k in drop {
            o.remove(*k);
        }
    }
    b
}

/// A join link's server and code: `https://bf.example.com/join/j…`, or a
/// bare code with `server`.
fn split_link(r: &Value) -> Result<(Option<String>, String)> {
    if let Some(url) = r["url"].as_str() {
        let (base, code) = url
            .trim()
            .trim_end_matches('/')
            .rsplit_once("/join/")
            .context("invalid: that isn't a join link (…/join/<code>)")?;
        return Ok((Some(base.to_string()), code.to_string()));
    }
    Ok((
        r["server"].as_str().map(str::to_string),
        s(r, "code")?.to_string(),
    ))
}

/// Adds `account` to `space` with `role` unless they're there already.
pub(crate) fn ensure_member(c: &Client, space: &str, account: &str, role: Role) -> Result<()> {
    let have = c.with_store(|st| st.role(space, account))?;
    let ok = have
        .as_deref()
        .is_some_and(|r| serde_json::from_value::<Role>(json!(r)).is_ok_and(|x| x >= role));
    if !ok {
        c.submit_now(
            space,
            Op::MemberSet {
                account: account.into(),
                role,
            },
        )?;
    }
    Ok(())
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    // Joining may make the account first.
    if action == "community_join" {
        return join(c, r);
    }
    // The directories are public: they work signed out, on any server.
    if matches!(
        action,
        "communities" | "community_directory" | "app_directory" | "community_templates"
    ) {
        let base = match (r["server"].as_str(), c.session()?) {
            (Some(sv), _) => crate::normalize_server(sv)?,
            (None, Some(sess)) => sess.server,
            (None, None) => bail!("server is required when signed out"),
        };
        let path = match action {
            "communities" => format!("/v1/public/communities?{}", filters(r)),
            "app_directory" if r["across"] == false => format!("/v1/public/apps?{}", filters(r)),
            "app_directory" => format!("/v1/public/directory?kind=apps&{}", filters(r)),
            "community_templates" => "/v1/public/community-templates".into(),
            _ if r["across"] == false => format!("/v1/public/communities?{}", filters(r)),
            _ => format!("/v1/public/directory?kind=communities&{}", filters(r)),
        };
        let resp = reqwest::blocking::Client::new()
            .get(format!("{}{path}", base.trim_end_matches('/')))
            .timeout(T)
            .send()?;
        let st = resp.status();
        let v: Value = resp.json().unwrap_or(Value::Null);
        if !st.is_success() {
            bail!("{}", v["error"].as_str().unwrap_or("refused"));
        }
        // A hidden server lists nothing to strangers, only to its people.
        if v["hidden"] == true {
            if let Some(sess) = c.session()?.filter(|x| x.server == base) {
                return c.get(&sess, &path, T);
            }
        }
        return Ok(v);
    }
    if action == "community_from_template" {
        return from_template(c, r);
    }
    let sess = c.require_session()?;
    let sp = |k: &str| -> Result<String> { Ok(enc(s(r, k)?)) };
    match action {
        "community" => c.get(&sess, &format!("/v1/community/{}", sp("space")?), T),
        "community_enable" => {
            let space = s(r, "space")?;
            // @furnace signs people in when they join: it must be an admin.
            let bot = crate::onboarding::furnace(c)?;
            ensure_member(c, space, &bot, Role::Admin)?;
            c.post(
                &sess,
                &format!("/v1/community/{}/enable", enc(space)),
                &body(r, &["space"]),
            )
        }
        "community_update" => c.put(
            &sess,
            &format!("/v1/community/{}", sp("space")?),
            &body(r, &["space"]),
        ),
        "community_approve" => c.post(
            &sess,
            &format!("/v1/community/{}/approve", sp("space")?),
            &json!({}),
        ),
        "community_link_create" => c.post(
            &sess,
            &format!("/v1/community/{}/links", sp("space")?),
            &body(r, &["space"]),
        ),
        "community_links" => c.get(&sess, &format!("/v1/community/{}/links", sp("space")?), T),
        "community_link_revoke" => c.delete(&sess, &format!("/v1/community/links/{}", sp("code")?)),
        "community_verify" => {
            let out = c.post(
                &sess,
                &format!("/v1/community/{}/verify", sp("space")?),
                &json!({"code": s(r, "code")?}),
            )?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "community_waiting" => c.get(&sess, &format!("/v1/community/{}/waiting", sp("space")?), T),
        "community_admit" => c.post(
            &sess,
            &format!("/v1/community/waiting/{}", sp("id")?),
            &json!({"accept": r["accept"].as_bool().unwrap_or(true)}),
        ),
        "community_moderate" => c.post(
            &sess,
            &format!("/v1/community/{}/moderate", sp("space")?),
            &body(r, &["space"]),
        ),
        "community_moderation" => c.get(
            &sess,
            &format!("/v1/community/{}/moderation", sp("space")?),
            T,
        ),
        "community_report" => c.post(
            &sess,
            "/v1/community/reports",
            &json!({"target": s(r, "target")?, "reason": r["reason"].as_str().unwrap_or("")}),
        ),
        "community_reports" => c.get(
            &sess,
            &format!(
                "/v1/community/{}/reports?state={}",
                sp("space")?,
                enc(r["state"].as_str().unwrap_or("open"))
            ),
            T,
        ),
        "community_report_resolve" => c.post(
            &sess,
            &format!("/v1/community/reports/{}", sp("id")?),
            &body(r, &["id"]),
        ),
        "community_post_open" => c.post(
            &sess,
            &format!("/v1/community/posts/{}/open", sp("post")?),
            &json!({"open": r["open"].as_bool().unwrap_or(true)}),
        ),
        "community_export" => c.post_long(
            &sess,
            &format!("/v1/community/{}/export", sp("space")?),
            &json!({}),
            Duration::from_secs(300),
        ),
        "community_import" => {
            let out = c.post_long(
                &sess,
                "/v1/community/import",
                &r["bundle"],
                Duration::from_secs(600),
            )?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "community_moved" => c.post(
            &sess,
            &format!("/v1/community/{}/moved", sp("space")?),
            &body(r, &["space"]),
        ),
        "self_serve_policy" => {
            let b = body(r, &[]);
            if b.as_object().is_some_and(|o| !o.is_empty()) {
                c.put(&sess, "/v1/admin/self-serve", &b)
            } else {
                c.get(&sess, "/v1/admin/self-serve", T)
            }
        }
        "apps" => c.get(
            &sess,
            if r["all"].as_bool().unwrap_or(false) {
                "/v1/apps?all=1"
            } else {
                "/v1/apps"
            },
            T,
        ),
        "app" => c.get(&sess, &format!("/v1/apps/{}", sp("app")?), T),
        "app_create" => c.post(&sess, "/v1/apps", &body(r, &[])),
        "app_update" => c.put(
            &sess,
            &format!("/v1/apps/{}", sp("app")?),
            &json!({"manifest": r["manifest"]}),
        ),
        "app_rotate" => c.post(
            &sess,
            &format!("/v1/apps/{}/rotate", sp("app")?),
            &json!({}),
        ),
        "app_approve" => c.post(
            &sess,
            &format!("/v1/apps/{}/approve", sp("app")?),
            &json!({}),
        ),
        "app_delete" => c.delete(&sess, &format!("/v1/apps/{}", sp("app")?)),
        "app_manifest_check" => c.post(
            &sess,
            "/v1/apps/manifest/check",
            &json!({"manifest": r["manifest"]}),
        ),
        "app_install" => {
            let space = s(r, "space")?;
            let app = c.get(&sess, &format!("/v1/apps/{}", sp("app")?), T)?;
            let bot = app["account"].as_str().context("no such app")?.to_string();
            let _ = c.sync_quiet(0);
            ensure_member(c, space, &bot, Role::Agent)?;
            let out = c.post(
                &sess,
                &format!(
                    "/v1/apps/{}/installs",
                    enc(app["id"].as_str().unwrap_or(""))
                ),
                &body(r, &["app"]),
            )?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "app_uninstall" => {
            let out = c.delete(
                &sess,
                &format!("/v1/apps/{}/installs/{}", sp("app")?, sp("space")?),
            )?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "space_apps" => c.get(&sess, &format!("/v1/spaces/{}/apps", sp("space")?), T),
        "commands" => c.get(&sess, &format!("/v1/spaces/{}/commands", sp("space")?), T),
        "command_run" => {
            let out = c.post(&sess, "/v1/apps/invoke", &body(r, &[]))?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "command_cancel" => c.post(
            &sess,
            &format!("/v1/apps/invocations/{}/cancel", sp("invocation")?),
            &json!({}),
        ),
        "command_invocations" => c.get(
            &sess,
            &match r["space"].as_str() {
                Some(space) => format!("/v1/apps/invocations?space={}", enc(space)),
                None => "/v1/apps/invocations".into(),
            },
            T,
        ),
        "app_action" => {
            let out = c.post(
                &sess,
                "/v1/apps/press",
                &json!({"target": s(r, "target")?, "button": s(r, "button")?}),
            )?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "community_template" => c.get(
            &sess,
            &format!("/v1/community/{}/template", sp("space")?),
            T,
        ),
        "directory_settings" => {
            let b = body(r, &[]);
            if b.as_object().is_some_and(|o| !o.is_empty()) {
                c.put(&sess, "/v1/admin/directory", &b)
            } else {
                c.get(&sess, "/v1/admin/directory", T)
            }
        }
        "app_list" => {
            let mut b = json!({"listed": r["listed"].as_bool().unwrap_or(true)});
            if let Some(h) = r["hub"].as_bool() {
                b["hub"] = json!(h);
            }
            c.put(&sess, &format!("/v1/apps/{}/listed", sp("app")?), &b)
        }
        // Fork links (spec §14.11).
        "community_forks" => c.get(&sess, &format!("/v1/community/{}/forks", sp("space")?), T),
        "community_fork_link" => c.post(
            &sess,
            &format!("/v1/community/{}/forks", sp("space")?),
            &body(r, &["space"]),
        ),
        "community_fork_accept" | "community_fork_decline" | "community_fork_stop" => {
            let mut b = body(r, &["link"]);
            b["do"] = json!(action.trim_start_matches("community_fork_"));
            c.post(&sess, &format!("/v1/community/forks/{}", sp("link")?), &b)
        }
        "credits" => c.get(&sess, &format!("/v1/credits?app={}", sp("app")?), T),
        "credits_grant" => c.post(&sess, "/v1/credits/grant", &body(r, &[])),
        other => bail!("unknown action {other:?}"),
    }
}

/// `community_join {url | server + code, handle?, name?, password?, email?,
/// stamp?, nonce?}`: makes an account with the link when not signed in,
/// then joins.
fn join(c: &Client, r: &Value) -> Result<Value> {
    let (server, code) = split_link(r)?;
    let sess = match c.session()? {
        Some(sess) => sess,
        None => {
            let server = server.context("server is required (or give the join link as url)")?;
            c.sign_in(
                &server,
                json!({"handle": s(r, "handle")?, "name": r["name"].as_str().unwrap_or(""),
                       "password": s(r, "password")?, "invite": code}),
                true,
            )?
        }
    };
    let mut b = json!({"code": code});
    for k in ["email", "stamp", "nonce"] {
        if let Some(v) = r[k].as_str() {
            b[k] = json!(v);
        }
    }
    let out = c.post(&sess, "/v1/community/join", &b)?;
    let _ = c.sync_quiet(0);
    Ok(out)
}

/// Directory filters as a query string.
fn filters(r: &Value) -> String {
    ["q", "category", "tag", "language", "sort", "limit", "hub"]
        .iter()
        .filter_map(|k| {
            let v = match &r[*k] {
                Value::String(v) => v.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => return None,
            };
            Some(format!("{k}={}", enc(&v)))
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// `community_from_template {name, template: id | template}`: a new space
/// made a community with the template's settings and starter posts, its
/// apps installed where this server has them.
fn from_template(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let name = s(r, "name")?;
    let t = match &r["template"] {
        Value::String(id) => {
            let all = c.get(&sess, "/v1/public/community-templates", T)?;
            all["templates"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| t["id"] == id.as_str())
                .cloned()
                .with_context(|| format!("not found: no template {id}"))?
        }
        Value::Object(_) => r["template"].clone(),
        _ => bail!("template is an id or a template"),
    };
    c.post(
        &sess,
        "/v1/community/templates/check",
        &json!({"template": t}),
    )?;
    let made = crate::actions::dispatch(c, &json!({"action": "create_space", "name": name}))?;
    let space = made["space"].as_str().context("no space")?.to_string();
    let _ = c.sync_quiet(0);
    let mut settings = t["settings"].clone();
    if !settings.is_object() {
        settings = json!({});
    }
    settings["action"] = json!("community_enable");
    settings["space"] = json!(space);
    let community = action(c, "community_enable", &settings)?;
    let mut posts = vec![];
    for p in t["posts"].as_array().into_iter().flatten() {
        let out = crate::actions::dispatch(
            c,
            &json!({"action": "post", "space": space, "title": p["title"], "body": p["body"].as_str().unwrap_or("")}),
        )?;
        let id = out["post"].as_str().unwrap_or_default().to_string();
        if p["open"] == true && community["state"] == "active" {
            let _ = c.post(
                &sess,
                &format!("/v1/community/posts/{}/open", enc(&id)),
                &json!({"open": true}),
            );
        }
        posts.push(id);
    }
    let mut installed = vec![];
    let mut missing = vec![];
    for a in t["apps"].as_array().into_iter().flatten() {
        let handle = a["handle"].as_str().unwrap_or("");
        let found = c.get(&sess, &format!("/v1/apps/{}", enc(handle)), T).ok();
        let same = found
            .as_ref()
            .is_some_and(|f| a["digest"].is_null() || f["digest"] == a["digest"]);
        if same {
            let mut req = json!({"app": handle, "space": space});
            if a["scopes"].is_array() {
                req["scopes"] = a["scopes"].clone();
            }
            match action(c, "app_install", &req) {
                Ok(_) => installed.push(json!(handle)),
                Err(e) => missing.push(json!({"handle": handle, "error": e.to_string()})),
            }
        } else {
            missing.push(json!({"handle": handle, "digest": a["digest"], "error": "not on this server; its owner can register the same manifest here"}));
        }
    }
    Ok(
        json!({"space": space, "community": community, "posts": posts,
              "apps_installed": installed, "apps_missing": missing}),
    )
}
