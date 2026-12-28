// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Telling the admins that this server is too old for something people's
//! apps can do (feature `needs`).
//!
//! An app that finds features this server lacks says so once
//! (`POST /v1/needs`). The server keeps one list for everyone and sends each
//! admin one direct message from @furnace. More features change the words of
//! that message instead of sending another, so admins hear once for each
//! version of the server, whoever asks and however often.
//!
//! What an app sends is only feature names and release numbers, both
//! checked: no words of a member's end up in a message from @furnace.

use crate::upkeep::{self, Install};
use crate::{blocking, db, ApiResult, Shared};
use anyhow::{ensure, Result};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::features::{release, valid_name, MAX_NAMED};
use blastfurnace_proto::{capabilities::Capabilities, new_id, Op, PostType};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

const KEY: &str = "needs_told";

#[derive(Deserialize)]
struct NeedsB {
    features: Vec<Need>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Need {
    pub feature: String,
    pub version: u32,
    /// The first server release with it, when the app knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

/// What the admins of this version of the server were told.
#[derive(Deserialize, Serialize, Default)]
struct Told {
    /// The server's version then; a newer server starts over.
    at: String,
    /// The handle of who came first.
    by: String,
    features: BTreeMap<String, (u32, Option<String>)>,
    /// Each admin's message: account to space and post.
    posts: BTreeMap<String, (String, String)>,
}

/// Takes the names worth telling: ones this server lacks (or has at an
/// older version), not switched off here, and not already told.
fn fresh(caps: &Capabilities, told: &Told, asked: &[Need]) -> Vec<Need> {
    let off = blastfurnace_proto::features::off(caps);
    let mut out: Vec<Need> = vec![];
    for n in asked {
        let known = told.features.get(&n.feature).map_or(0, |(v, _)| *v);
        if valid_name(&n.feature)
            && (1..=99).contains(&n.version)
            && !caps.has(&n.feature, n.version)
            && !off.contains(&n.feature.as_str())
            && known < n.version
            && !out.iter().any(|o| o.feature == n.feature)
            && (known > 0 || told.features.len() + out.len() < MAX_NAMED)
        {
            out.push(Need {
                // A release this server already is can't be what it lacks.
                release: n
                    .release
                    .clone()
                    .filter(|r| release(r) > release(upkeep::version())),
                ..n.clone()
            });
        }
    }
    out
}

/// `reports.daily` as words: "Reports daily".
fn words(name: &str) -> String {
    let s = name.replace(['.', '_'], " ");
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

const TITLE: &str = "This Blastfurnace server needs an update";

fn body(t: &Told, install: Install, latest: Option<&str>) -> String {
    let mut out = String::from(
        "People here have an app with features this server is too old for. They start to work once Blastfurnace is updated; everything else goes on as before.\n\n",
    );
    for (f, (v, r)) in &t.features {
        out.push_str(&format!("- {} (`{f}`", words(f)));
        if *v > 1 {
            out.push_str(&format!(", version {v}"));
        }
        out.push(')');
        if let Some(r) = r {
            out.push_str(&format!(": Blastfurnace {r} or newer"));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "\nThis server runs {}. The first app to ask was @{}'s.\n\nTo update:\n\n",
        t.at, t.by
    ));
    // Only a version this server heard of from the project itself goes into
    // a command.
    let steps = match (install, latest) {
        (i, Some(v)) => upkeep::steps(i, v),
        (Install::Homebrew { .. } | Install::Syrup, None) => upkeep::steps(install, ""),
        (_, None) => vec![format!(
            "The newest release and how to install it: {}",
            upkeep::RELEASES
        )],
    };
    for (i, s) in steps.iter().enumerate() {
        out.push_str(&format!("{}. {s}\n", i + 1));
    }
    out.push_str("\nIf more is asked for, this message changes. You won't get another one until the server has been updated.");
    out
}

fn told(s: &Store) -> Result<Told> {
    let t: Told = s
        .meta_get(KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    Ok(if t.at == upkeep::version() {
        t
    } else {
        Told {
            at: upkeep::version().into(),
            ..Default::default()
        }
    })
}

/// What people's apps asked for that this server lacks, for the admin page.
pub fn state(s: &Store) -> Result<serde_json::Value> {
    Ok(told(s)?
        .features
        .iter()
        .map(|(f, (v, r))| json!({"feature": f, "version": v, "release": r}))
        .collect())
}

/// Adds what's new to the list and tells the admins. Returns whether there
/// was anything new.
pub(crate) fn ask(srv: &Shared, s: &mut Store, account: &str, asked: &[Need]) -> Result<bool> {
    let caps = &srv.capabilities;
    let mut t = told(s)?;
    let new = fresh(caps, &t, asked);
    if new.is_empty() {
        return Ok(false);
    }
    if t.by.is_empty() {
        t.by = s.account(account)?.map(|a| a.handle).unwrap_or_default();
    }
    for n in new {
        t.features.insert(n.feature, (n.version, n.release));
    }
    let known = upkeep::known_newer(s)?;
    let text = body(&t, upkeep::installed(), known.as_deref());
    let admins: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM srv_accounts WHERE admin = 1")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for a in admins {
        if let Some((space, post)) = t.posts.get(&a) {
            // An admin who deleted it or left has heard: not again.
            if let Err(e) = srv.wf_apply(
                s,
                space,
                Op::PostEdit {
                    post: post.clone(),
                    title: None,
                    body: Some(text.clone()),
                    card: None,
                },
            ) {
                crate::report!("needs: an admin's message wasn't changed: {e:#}");
            }
            continue;
        }
        let space = srv.bot_dm(s, &a)?;
        let post = new_id("p");
        srv.wf_apply(
            s,
            &space,
            Op::PostCreate {
                post: post.clone(),
                title: TITLE.into(),
                body: text.clone(),
                post_type: PostType::Discussion,
                no_bump: false,
                card: None,
            },
        )?;
        t.posts.insert(a, (space, post));
        // Kept at once, so a failure further on doesn't send this again.
        s.meta_set(KEY, &serde_json::to_string(&t)?)?;
    }
    s.meta_set(KEY, &serde_json::to_string(&t)?)?;
    Ok(true)
}

/// `POST /v1/needs` {features: [{feature, version, release?}]} -> {ok, new}:
/// a person's app says what this server is too old for.
async fn needs_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<NeedsB>) -> ApiResult {
    let a = crate::onboarding::in_person(&srv, &h).await?;
    let new = blocking(move || {
        ensure!(
            b.features.len() <= 1000,
            "invalid: too many features at once"
        );
        let new = srv.with_store(|s| {
            // Someone who only visits a community isn't one of the team.
            if !db::is_admin(s, &a.account)? && crate::community::is_link_guest(s, &a.account)? {
                return Ok(false);
            }
            ask(&srv, s, &a.account, &b.features)
        })?;
        if new {
            srv.notify_pub();
        }
        Ok(new)
    })
    .await?;
    Ok(Json(json!({ "ok": true, "new": new })))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/needs", post(needs_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(feature: &str, version: u32, release: Option<&str>) -> Need {
        Need {
            feature: feature.into(),
            version,
            release: release.map(str::to_string),
        }
    }

    #[test]
    fn only_checked_names_this_server_lacks_are_told() {
        let caps = Capabilities::new("s/1", [("posts", 1), ("search", 1)]);
        let mut t = Told::default();
        t.features.insert("reports.daily".into(), (1, None));
        let asked = [
            need("posts", 1, None),
            need("search", 2, Some("999.0.0")),
            need("search", 2, None),
            need("signin.email", 1, None),
            need("reports.daily", 1, None),
            need("Click [here](https://evil.example)", 1, None),
            need("sleepers", 1, Some("0.0.1")),
            need("huge", 4_000_000, None),
        ];
        assert_eq!(
            fresh(&caps, &t, &asked),
            vec![
                need("search", 2, Some("999.0.0")),
                need("sleepers", 1, None)
            ]
        );
        // The list has an end, whatever is sent.
        let many: Vec<Need> = (0..500).map(|i| need(&format!("f{i}"), 1, None)).collect();
        assert_eq!(fresh(&caps, &t, &many).len(), MAX_NAMED - 1);
    }

    #[test]
    fn a_version_from_an_app_never_reaches_a_command() {
        let mut t = Told {
            at: "1.0.6".into(),
            by: "ken".into(),
            ..Default::default()
        };
        t.features
            .insert("reports.daily".into(), (1, Some("999.0.0".into())));
        for i in [Install::Docker, Install::Other, Install::Systemd] {
            let b = body(&t, i, None);
            assert!(!b.contains("v999"), "{b}");
            assert!(b.contains(upkeep::RELEASES), "{b}");
            assert!(body(&t, i, Some("1.1.0")).contains("v1.1.0"));
        }
        let b = body(&t, Install::Homebrew { head: false }, None);
        assert!(b.contains("Reports daily (`reports.daily`)"), "{b}");
        assert!(b.contains("brew upgrade blastfurnace"), "{b}");
        assert!(body(&t, Install::Syrup, None).contains("Update Syrup"));
    }
}
