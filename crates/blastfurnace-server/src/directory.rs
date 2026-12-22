// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Finding communities and apps (feature `community.directory`), and
//! starting a community from a template (`community.templates`).
//!
//! - **On a server.** `GET /v1/public/communities` and `GET
//!   /v1/public/apps` list what owners chose to list (communities with
//!   `listed`, apps with `app_list`), searchable by words, category, tag
//!   and language.
//! - **Across servers.** `GET /v1/public/directory` adds what other
//!   servers list: the servers this one federates with and any the admin
//!   names (`/v1/admin/directory`). Each server answers for itself; this
//!   one only gathers, caches for five minutes, and marks every remote
//!   entry with the server it came from. No central list: a fork, or a
//!   brand-new server, is found as soon as someone adds it.
//! - **Templates.** A template is a portable JSON document (settings,
//!   starter posts, apps by manifest digest and handle); the server ships
//!   a few and makes one from any community (`/v1/community/{space}/template`);
//!   the client builds a community from one.

use crate::community::{self, CATEGORIES};
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// Whether a directory entry matches the filters `q`, `category`, `tag`
/// and `language`.
pub fn matches(v: &Value, f: &HashMap<String, String>) -> bool {
    let text = |k: &str| v[k].as_str().unwrap_or("").to_lowercase();
    if let Some(c) = f.get("category").filter(|c| !c.is_empty()) {
        if text("category") != c.to_lowercase() {
            return false;
        }
    }
    if let Some(l) = f.get("language").filter(|l| !l.is_empty()) {
        if text("language") != l.to_lowercase() {
            return false;
        }
    }
    let tags: Vec<String> = v["tags"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_lowercase))
                .collect()
        })
        .unwrap_or_default();
    if let Some(t) = f.get("tag").filter(|t| !t.is_empty()) {
        if !tags.contains(&t.to_lowercase()) {
            return false;
        }
    }
    if let Some(q) = f.get("q").filter(|q| !q.trim().is_empty()) {
        let hay = format!(
            "{} {} {} {} {} {}",
            text("name"),
            text("handle"),
            text("description"),
            text("topic"),
            tags.join(" "),
            v["commands"]
                .as_array()
                .map(|c| c
                    .iter()
                    .filter_map(|c| c["name"].as_str())
                    .collect::<Vec<_>>()
                    .join(" "))
                .unwrap_or_default()
        );
        // Every word must appear.
        if !q.to_lowercase().split_whitespace().all(|w| hay.contains(w)) {
            return false;
        }
    }
    true
}

/// Sorts entries: `members` (default; apps' installs), `new` or `name`.
pub fn sort(v: &mut [Value], how: Option<&str>) {
    match how.unwrap_or("members") {
        "name" => v.sort_by_key(|x| x["name"].as_str().unwrap_or("").to_lowercase()),
        "new" => v.sort_by_key(|x| std::cmp::Reverse(x["created_at"].as_i64().unwrap_or(0))),
        _ => v.sort_by_key(|x| std::cmp::Reverse(x["members"].as_i64().unwrap_or(0))),
    }
}

// MARK: across servers

#[derive(Default)]
struct Cache {
    at: HashMap<String, (i64, Vec<Value>)>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
const CACHE_MS: i64 = 5 * 60_000;
const MAX_PEERS: usize = 20;
const MAX_REMOTE_BYTES: usize = 1 << 20;

/// `{federated, peers}`: whether to ask the servers this one federates
/// with, and other servers to ask.
pub fn settings(s: &Store) -> Result<Value> {
    let peers: Vec<String> = s
        .meta_get("directory_peers")?
        .and_then(|p| serde_json::from_str(&p).ok())
        .unwrap_or_default();
    let federated = s.meta_get("directory_federated")?.as_deref() != Some("0");
    Ok(json!({"federated": federated, "peers": peers}))
}

pub fn set_settings(s: &Store, actor: &str, b: &Value) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins set where the directory looks"
    );
    if let Some(f) = b["federated"].as_bool() {
        s.meta_set("directory_federated", if f { "1" } else { "0" })?;
    }
    if let Some(p) = b["peers"].as_array() {
        let mut list = vec![];
        for u in p {
            let u = u
                .as_str()
                .context("invalid: peers are addresses")?
                .trim()
                .trim_end_matches('/');
            ensure!(
                crate::federation::url_ok(u),
                "invalid: {u} must be an https:// address"
            );
            list.push(u.to_string());
        }
        ensure!(
            list.len() <= MAX_PEERS,
            "invalid: at most {MAX_PEERS} peers"
        );
        list.sort();
        list.dedup();
        s.meta_set("directory_peers", &serde_json::to_string(&list)?)?;
    }
    db::audit(s, actor, "directory_settings", &b.to_string())?;
    settings(s)
}

/// The servers to ask: the admin's list, then federation peers.
fn peer_urls(s: &Store) -> Result<Vec<String>> {
    let st = settings(s)?;
    let mut out: Vec<String> = st["peers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_string))
        .collect();
    if st["federated"] == true {
        let mut q = s
            .conn()
            .prepare("SELECT url FROM fed_peers ORDER BY domain")?;
        for u in q.query_map([], |r| r.get::<_, String>(0))? {
            let u = u?;
            // The federation endpoint is <base>/v1/federation.
            let base = u
                .trim_end_matches('/')
                .trim_end_matches("/v1/federation")
                .to_string();
            if crate::federation::url_ok(&base) && !out.contains(&base) {
                out.push(base);
            }
        }
    }
    out.truncate(MAX_PEERS);
    Ok(out)
}

/// Keeps only plain fields from another server's entry, so nothing it
/// sends becomes a link or markup here.
fn clean(kind: &str, v: &Value, server: &str) -> Option<Value> {
    let st = |k: &str, n: usize| -> Value {
        json!(v[k]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(n)
            .collect::<String>())
    };
    let link = |k: &str| -> Value {
        match v[k].as_str() {
            Some(u) if u.starts_with(server) && crate::federation::url_ok(u) => json!(u),
            _ => Value::Null,
        }
    };
    let tags: Vec<Value> = v["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .take(5)
        .filter_map(|t| {
            t.as_str()
                .map(|t| json!(t.chars().take(24).collect::<String>()))
        })
        .collect();
    let mut out = json!({
        "name": st("name", 100), "description": st("description", 2000),
        "category": st("category", 24), "tags": tags, "language": st("language", 16),
        "members": v["members"].as_i64().unwrap_or(0).max(0),
        "created_at": v["created_at"].as_i64(),
        "server": server, "remote": true,
    });
    if out["name"] == "" {
        return None;
    }
    if kind == "communities" {
        out["space"] = st("space", 40);
        out["topic"] = st("topic", 300);
        out["verification"] = st("verification", 16);
        out["join_url"] = link("join_url");
        if v["forked_from"].is_object() {
            let f = &v["forked_from"];
            out["forked_from"] = json!({
                "server": f["server"].as_str().unwrap_or("").chars().take(200).collect::<String>(),
                "space": f["space"].as_str().unwrap_or("").chars().take(40).collect::<String>(),
            });
        }
        if v["moved_to"].is_object() {
            out["moved_to"] = json!({"server": v["moved_to"]["server"].as_str().unwrap_or("").chars().take(200).collect::<String>()});
        }
    } else {
        out["handle"] = st("handle", 32);
        out["id"] = st("id", 40);
        out["digest"] = st("digest", 64);
        out["installs"] = json!(v["installs"].as_i64().unwrap_or(0).max(0));
        out["members"] = out["installs"].clone();
        out["commands"] = json!(v["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .take(50)
            .map(|c| json!({"name": c["name"].as_str().unwrap_or("").chars().take(32).collect::<String>(),
                            "description": c["description"].as_str().unwrap_or("").chars().take(200).collect::<String>()}))
            .collect::<Vec<_>>());
        // The manifest is portable: register it on your own server.
        if v["manifest"].is_object() {
            if let Ok(m) = blastfurnace_proto::apps::Manifest::from_json(&v["manifest"]) {
                out["manifest"] = json!(m);
            }
        }
    }
    Some(out)
}

/// Requests to one peer's directory a minute, whatever the queries: past
/// this, a stale answer is used or the peer is left out (security review
/// 2026-12-18, item 13).
const PEER_ASKS_PER_MINUTE: usize = 20;

static PEER_ASKS: std::sync::Mutex<Option<HashMap<String, Vec<i64>>>> = std::sync::Mutex::new(None);

/// Whether `base` may be asked now; counts the ask.
fn may_ask(base: &str) -> bool {
    let now = now_ms();
    let Ok(mut g) = PEER_ASKS.lock() else {
        return false;
    };
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 1000 {
        m.retain(|_, v| v.iter().any(|t| now - *t < 60_000));
    }
    let v = m.entry(base.to_string()).or_default();
    v.retain(|t| now - *t < 60_000);
    if v.len() >= PEER_ASKS_PER_MINUTE {
        return false;
    }
    v.push(now);
    true
}

async fn fetch(base: String, kind: &'static str, query: String) -> Vec<Value> {
    let key = format!("{kind} {base}?{query}");
    let cached = CACHE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|c| c.at.get(&key).cloned()));
    if let Some((at, v)) = &cached {
        if now_ms() - at < CACHE_MS {
            return v.clone();
        }
    }
    if !may_ask(&base) {
        return cached.map(|c| c.1).unwrap_or_default();
    }
    let c = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();
    let url = format!("{base}/v1/public/{kind}?{query}");
    let mut out = vec![];
    if let Ok(r) = c.get(&url).send().await {
        if r.status().is_success() {
            // Read no more than that, not all and then check.
            if let Ok(b) = crate::outbound::read_capped(r, MAX_REMOTE_BYTES).await {
                if let Ok(v) = serde_json::from_slice::<Value>(&b) {
                    for e in v[kind].as_array().into_iter().flatten().take(200) {
                        if let Some(e) = clean(kind, e, &base) {
                            out.push(e);
                        }
                    }
                }
            }
        }
    }
    if let Ok(mut g) = CACHE.lock() {
        let c = g.get_or_insert_with(Cache::default);
        if c.at.len() > 1000 {
            c.at.clear();
        }
        c.at.insert(key, (now_ms(), out.clone()));
    }
    out
}

fn query_string(f: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = f
        .keys()
        .filter(|k| matches!(k.as_str(), "q" | "category" | "tag" | "language"))
        .collect();
    keys.sort();
    keys.iter()
        .map(|k| format!("{k}={}", enc(&f[*k])))
        .collect::<Vec<_>>()
        .join("&")
}

pub(crate) fn enc(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `GET /v1/public/directory?kind=communities|apps&q=&category=&tag=&language=&sort=`:
/// this server's entries and those of the servers it asks.
async fn r_directory(
    State(srv): State<Shared>,
    Query(f): Query<HashMap<String, String>>,
) -> ApiResult {
    crate::desk::limit("public_directory", 300, 60_000)?;
    let kind: &'static str = if f.get("kind").map(String::as_str) == Some("apps") {
        "apps"
    } else {
        "communities"
    };
    let (mine, peers) = {
        let s2 = srv.clone();
        let f2 = f.clone();
        blocking(move || {
            s2.with_store(|s| {
                let mine = if kind == "apps" {
                    crate::apps::public_apps(&s2, s, &f2)?
                } else {
                    community::public_list(&s2, s, &f2)?
                };
                Ok((mine, peer_urls(s)?))
            })
        })
        .await?
    };
    let q = query_string(&f);
    let me = srv.config.public_url.trim_end_matches('/').to_string();
    let tasks: Vec<_> = peers
        .into_iter()
        .filter(|p| *p != me)
        .map(|p| tokio::spawn(fetch(p, kind, q.clone())))
        .collect();
    let mut all: Vec<Value> = mine[kind].as_array().cloned().unwrap_or_default();
    for e in &mut all {
        e["how"] = json!("here");
    }
    let mut servers = vec![json!({"server": me, "count": all.len()})];
    for t in tasks {
        if let Ok(v) = t.await {
            if let Some(first) = v.first() {
                servers.push(json!({"server": first["server"], "count": v.len()}));
            }
            all.extend(v.into_iter().filter(|e| matches(e, &f)).map(|mut e| {
                e["how"] = json!("peer");
                e
            }));
        }
    }
    // The hub's directory (spec §16.9): what servers anywhere publish there,
    // each checked against its server's signed profile.
    if f.get("hub").map(String::as_str) != Some("false") {
        let hk = if kind == "apps" { "app" } else { "community" };
        match crate::hub::listings::search(&srv, hk, &f).await {
            Ok(found) => {
                let n = found.len();
                for e in found {
                    let dup = all.iter().any(|x| {
                        if kind == "apps" {
                            x["digest"] == e["digest"]
                                && x["server"].as_str().map(|u| u.trim_end_matches('/'))
                                    == e["server"].as_str().map(|u| u.trim_end_matches('/'))
                        } else {
                            x["space"] == e["space"]
                                && x["server"].as_str().map(|u| u.trim_end_matches('/'))
                                    == e["server"].as_str().map(|u| u.trim_end_matches('/'))
                        }
                    });
                    if !dup && matches(&e, &f) {
                        all.push(e);
                    }
                }
                if n > 0 {
                    servers.push(json!({"server": "hub", "count": n}));
                }
            }
            Err(e) => crate::admin::log("warning", format!("directory: hub: {e}")),
        }
    }
    sort(&mut all, f.get("sort").map(String::as_str));
    let limit = f
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(100usize)
        .min(500);
    all.truncate(limit);
    Ok(Json(
        json!({kind: all, "servers": servers, "categories": CATEGORIES}),
    ))
}

// MARK: templates

/// The templates every server offers.
pub fn builtin_templates() -> Vec<Value> {
    vec![
        json!({
            "id": "launch", "name": "Product launch",
            "description": "A public home for a product and its bot: announcements, a help thread guests can write in, and a place for feedback.",
            "settings": {"listed": true, "category": "software", "guest_write": "open_posts", "guest_commands": true, "slow_mode_secs": 0,
                         "rules": "Be kind. Keep each thread to one topic. No spam or self-promotion."},
            "posts": [
                {"title": "Welcome", "body": "Start here: what this is, how to get help, and the rules.", "open": false},
                {"title": "Ask for help", "body": "Ask anything here. Run the bot's commands with /.", "open": true},
                {"title": "Feedback and ideas", "body": "What should we build next?", "open": true}
            ],
            "apps": []
        }),
        json!({
            "id": "support", "name": "Customer support",
            "description": "Customers help each other; your team answers. Pairs with a Counter desk for private questions.",
            "settings": {"listed": true, "category": "support", "guest_write": "all", "guest_uploads": true, "slow_mode_secs": 30,
                         "rules": "Don't post order numbers or personal details here; use the help desk for those."},
            "posts": [
                {"title": "Welcome", "body": "Search before you ask; someone may have answered already.", "open": false},
                {"title": "Known issues", "body": "What we know about and are fixing.", "open": false}
            ],
            "apps": []
        }),
        json!({
            "id": "open-source", "name": "Open-source project",
            "description": "Contributors and users: help, development talk and releases.",
            "settings": {"listed": true, "category": "open-source", "guest_write": "all", "slow_mode_secs": 0,
                         "rules": "Follow the code of conduct. File bugs in the tracker; discuss them here."},
            "posts": [
                {"title": "Welcome", "body": "How to contribute, where the code lives, and the code of conduct.", "open": false},
                {"title": "Help", "body": "Questions about using the project.", "open": true},
                {"title": "Releases", "body": "Release notes are posted here.", "open": false}
            ],
            "apps": []
        }),
        json!({
            "id": "creator", "name": "Creator or artist",
            "description": "Share work, take requests and run your own bot for fans.",
            "settings": {"listed": true, "category": "art", "guest_write": "open_posts", "guest_uploads": true, "slow_mode_secs": 10,
                         "rules": "Credit other people's work. No AI-generated images posted as your own."},
            "posts": [
                {"title": "Welcome", "body": "Say hello and show what you make.", "open": true},
                {"title": "Show and tell", "body": "Post your work here.", "open": true}
            ],
            "apps": []
        }),
        json!({
            "id": "gaming", "name": "Gaming group",
            "description": "A game's or a group's home: looking for group, clips and events.",
            "settings": {"listed": true, "category": "gaming", "guest_write": "all", "guest_uploads": true, "slow_mode_secs": 5,
                         "rules": "No cheats, no harassment, no spoilers without a warning."},
            "posts": [
                {"title": "Looking for group", "body": "Find people to play with.", "open": true},
                {"title": "Clips", "body": "Your best moments.", "open": true}
            ],
            "apps": []
        }),
    ]
}

/// Checks a template (built in, exported, or written by hand).
pub fn check_template(t: &Value) -> Result<()> {
    ensure!(
        t["name"]
            .as_str()
            .is_some_and(|n| !n.trim().is_empty() && n.len() <= 100),
        "invalid: a template has a name"
    );
    let mut st = community::Settings::default();
    let given = &t["settings"];
    ensure!(
        given.is_null() || given.is_object(),
        "invalid: settings is an object"
    );
    let mut cur = serde_json::to_value(&st)?;
    for (k, v) in given.as_object().into_iter().flatten() {
        ensure!(
            k != "notify_url",
            "invalid: a template can't carry a notify_url"
        );
        if cur.get(k).is_some() {
            cur[k] = v.clone();
        }
    }
    st = serde_json::from_value(cur).map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
    st.check(None)?;
    let posts = t["posts"].as_array().cloned().unwrap_or_default();
    ensure!(posts.len() <= 20, "invalid: at most 20 starter posts");
    for p in &posts {
        ensure!(
            p["title"]
                .as_str()
                .is_some_and(|x| !x.trim().is_empty() && x.len() <= 300)
                && p["body"].as_str().unwrap_or("").len() <= 20_000,
            "invalid: each starter post has a title (and a body under 20 KB)"
        );
    }
    ensure!(
        t["apps"].as_array().is_none_or(|a| a.len() <= 20),
        "invalid: at most 20 apps"
    );
    Ok(())
}

/// `community_template {space}`: a template made from a community: its
/// settings (no notify_url), its first posts' titles and bodies, and its
/// apps by handle and manifest digest. Space admins.
pub fn export_template(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        community::can(s, space, actor, "community.manage")?,
        "forbidden: space admins make templates from a community"
    );
    let c = community::show_raw(s, space)?.context("not found: that space isn't a community")?;
    let mut settings = serde_json::to_value(&c)?;
    if let Some(o) = settings.as_object_mut() {
        o.remove("notify_url");
    }
    let (name, topic): (String, String) = s.conn().query_row(
        "SELECT name, COALESCE(topic, '') FROM spaces WHERE id = ?1",
        [space],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut q = s.conn().prepare(
        "SELECT p.id, p.title, p.body, EXISTS(SELECT 1 FROM srv_community_open_posts o WHERE o.post = p.id)
         FROM posts p WHERE p.space = ?1 AND p.deleted = 0 ORDER BY p.created_at LIMIT 20",
    )?;
    let posts = q
        .query_map([space], |r| {
            Ok(json!({"title": r.get::<_, String>(1)?, "body": r.get::<_, String>(2)?, "open": r.get::<_, bool>(3)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let apps: Vec<Value> = crate::apps::bundle_apps(s, space)?
        .into_iter()
        .map(|a| json!({"handle": a["manifest"]["handle"].as_str().map(str::to_string)
                            .unwrap_or_else(|| blastfurnace_proto::apps::handle_from_name(a["manifest"]["name"].as_str().unwrap_or(""))),
                        "digest": a["digest"], "scopes": a["scopes"], "manifest": a["manifest"]}))
        .collect();
    let t = json!({"id": format!("from-{space}"), "name": name, "description": topic,
                   "settings": settings, "posts": posts, "apps": apps,
                   "format": "blastfurnace.community-template", "version": 1});
    check_template(&t)?;
    db::audit(s, actor, "community_template_exported", space)?;
    Ok(t)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/public/directory", get(r_directory))
        .route("/v1/public/community-templates", get(r_templates))
        .route("/v1/community/templates/check", post(r_check_template))
        .route("/v1/community/{space}/template", get(r_export_template))
        .route("/v1/admin/directory", get(r_settings).put(r_set_settings))
}

async fn r_templates() -> ApiResult {
    Ok(Json(json!({"templates": builtin_templates()})))
}

async fn r_check_template(Json(b): Json<Value>) -> ApiResult {
    check_template(&b["template"])?;
    Ok(Json(json!({"ok": true})))
}

async fn r_export_template(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| export_template(s, &a.account, &space))).await?,
    ))
}

async fn r_settings(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                ensure!(db::is_admin(s, &a.account)?, "forbidden: server admins");
                settings(s)
            })
        })
        .await?,
    ))
}

async fn r_set_settings(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_settings(s, &a.account, &b))).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_valid_and_search_matches() {
        for t in builtin_templates() {
            check_template(&t).unwrap();
        }
        let v = json!({"name": "Kiln", "description": "Pictures from words", "tags": ["art"], "category": "art"});
        let f = |q: &str| HashMap::from([("q".to_string(), q.to_string())]);
        assert!(matches(&v, &f("kiln pictures")));
        assert!(!matches(&v, &f("kiln video")));
        assert!(matches(
            &v,
            &HashMap::from([("category".into(), "art".into())])
        ));
        assert!(!matches(
            &v,
            &HashMap::from([("tag".into(), "music".into())])
        ));
        // A remote entry can't smuggle a link to another site.
        let e = clean(
            "communities",
            &json!({"name": "X", "join_url": "https://evil.example/join/x"}),
            "https://good.example",
        )
        .unwrap();
        assert!(e["join_url"].is_null());
    }
}
