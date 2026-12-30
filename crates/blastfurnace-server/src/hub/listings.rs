// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Communities and apps in a hub's directory (spec §16.9; features `hub`,
//! `community.directory`).
//!
//! A server's own directory (`/v1/public/directory`) already gathers what
//! the servers it knows list. With the hub's `directory` service on, it can
//! also **publish** to the hub, and **find** what any server publishes
//! there, so a community or a portable app can be found from anywhere
//! without a central authority:
//!
//! - **Opting in.** A community is published when its owners list it
//!   (`listed`) and also turn on `hub_listed`; an app when its owner lists
//!   it and asks for the hub (`app_list {hub: true}`). Nothing is
//!   published otherwise.
//! - **Publishing.** Each entry is a [`Listing`] signed by this server's
//!   federation key: name, description, category, tags, language, the
//!   join link on this server (a community) or this server's address (an
//!   app, with its manifest and digest), and a rounded member or install
//!   count. It is republished with the profile every 30 minutes and
//!   unpublished as soon as it shouldn't be listed any more.
//! - **Finding.** The hub's answer is checked like a lookup's: each
//!   listing against its server's profile (itself checked, and against a
//!   pinned key when there is one). Entries found this way are marked
//!   `how: "hub"`. Joining or installing then happens on the entry's own
//!   server, never through the hub.

use super::*;
use blastfurnace_proto::hub::{round_count, Listing, LISTING_KINDS};
use std::collections::HashMap;

/// How long a search's answer is kept.
const CACHE_MS: i64 = 5 * 60_000;
/// Results taken from one answer.
const MAX_RESULTS: usize = 200;

fn on(s: &Store) -> bool {
    let st = settings(s);
    !st.url.is_empty() && st.services.directory
}

/// What this server wants listed now: `(kind, local id, listing)`.
fn wanted(srv: &Server, s: &Store) -> Result<Vec<(String, String, Listing)>> {
    if srv.hidden() {
        return Ok(vec![]);
    }
    let f = fed::settings(s);
    let now = now_ms();
    let base = |kind: &str, id: &str, v: &Value| Listing {
        v: 1,
        kind: kind.into(),
        domain: f.domain.clone(),
        key_id: String::new(),
        id: id.into(),
        name: v["name"].as_str().unwrap_or("").chars().take(200).collect(),
        description: v["description"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(2000)
            .collect(),
        category: v["category"].as_str().unwrap_or("").into(),
        tags: v["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_string))
            .take(5)
            .collect(),
        language: v["language"].as_str().unwrap_or("").into(),
        url: String::new(),
        members: round_count(v["members"].as_u64().unwrap_or(0)),
        manifest: None,
        at: now,
        sig: String::new(),
    };
    let key = fed::key(s)?;
    let mut out = vec![];
    for c in crate::community::hub_wanted(srv, s)? {
        let space = c["space"].as_str().unwrap_or("").to_string();
        let mut l = base("community", &space, &c);
        l.url = c["join_url"].as_str().unwrap_or("").to_string();
        if l.name.trim().is_empty() || !fed::url_ok(&l.url) {
            continue;
        }
        out.push(("community".to_string(), space, l.sign(&key)));
    }
    let want: Vec<String> = s
        .conn()
        .prepare("SELECT local FROM hub_listings WHERE kind = 'app' AND want = 1")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !want.is_empty() {
        let apps = crate::apps::public_apps(srv, s, &HashMap::new())?;
        for a in apps["apps"].as_array().into_iter().flatten() {
            let id = a["id"].as_str().unwrap_or("").to_string();
            if !want.contains(&id) {
                continue;
            }
            let mut l = base("app", a["digest"].as_str().unwrap_or(""), a);
            l.members = round_count(a["installs"].as_u64().unwrap_or(0));
            l.url = srv.config.public_url.trim_end_matches('/').to_string();
            l.manifest = Some(a["manifest"].clone());
            if !fed::url_ok(&l.url) {
                continue;
            }
            out.push(("app".to_string(), id, l.sign(&key)));
        }
    }
    Ok(out)
}

/// An app's owner asks for (or stops) its hub listing.
pub fn want_app(s: &Store, app: &str, on: bool) -> Result<()> {
    s.conn().execute(
        "INSERT INTO hub_listings(kind, local, want) VALUES ('app', ?1, ?2)
         ON CONFLICT(kind, local) DO UPDATE SET want = ?2",
        params![app, on],
    )?;
    Ok(())
}

/// Whether an app asked to be listed on the hub.
pub fn app_wanted(s: &Store, app: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT want FROM hub_listings WHERE kind = 'app' AND local = ?1",
            [app],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Publish what should be listed and unpublish what shouldn't any more.
/// Answers `{published, removed, errors}`.
pub async fn sync(srv: &Shared) -> Result<Value> {
    if !srv.with_store(|s| Ok(on(s)))? {
        return Ok(json!({"published": 0, "removed": 0, "errors": []}));
    }
    let (want, held) = srv.with_store(|s| {
        let held: Vec<(String, String, String)> = s
            .conn()
            .prepare("SELECT kind, local, id FROM hub_listings WHERE published_at > 0")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((wanted(srv, s)?, held))
    })?;
    let (mut published, mut removed, mut errors) = (0, 0, vec![]);
    for (kind, local, l) in &want {
        let r = call(
            srv,
            "PUT",
            &format!("/listings/{kind}/{}", l.id),
            Some(&serde_json::to_value(l)?),
            Duration::from_secs(20),
        )
        .await;
        let (k, lo, id) = (kind.clone(), local.clone(), l.id.clone());
        match r {
            Ok(_) => {
                published += 1;
                srv.with_store(move |s| {
                    s.conn().execute(
                        "INSERT INTO hub_listings(kind, local, id, published_at) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(kind, local) DO UPDATE SET id = ?3, published_at = ?4, error = NULL",
                        params![k, lo, id, now_ms()],
                    )?;
                    Ok(())
                })?;
            }
            Err(e) => {
                let msg = e.to_string();
                errors.push(json!({"kind": kind, "id": local, "error": msg}));
                srv.with_store(move |s| {
                    s.conn().execute(
                        "INSERT INTO hub_listings(kind, local, error) VALUES (?1, ?2, ?3)
                         ON CONFLICT(kind, local) DO UPDATE SET error = ?3",
                        params![k, lo, msg],
                    )?;
                    Ok(())
                })?;
            }
        }
    }
    // Gone, unlisted, or listed under another id (an app's new manifest).
    for (kind, local, id) in held {
        if want
            .iter()
            .any(|(k, lo, l)| *k == kind && *lo == local && l.id == id)
        {
            continue;
        }
        match call(
            srv,
            "DELETE",
            &format!("/listings/{kind}/{id}"),
            None,
            Duration::from_secs(20),
        )
        .await
        {
            Ok(_) => {
                removed += 1;
                let still = want.iter().any(|(k, lo, _)| *k == kind && *lo == local);
                srv.with_store(move |s| {
                    if !still {
                        s.conn().execute(
                            "UPDATE hub_listings SET published_at = 0, id = '' WHERE kind = ?1 AND local = ?2",
                            params![kind, local],
                        )?;
                    }
                    Ok(())
                })?;
            }
            Err(e) => errors.push(json!({"kind": kind, "id": local, "error": e.to_string()})),
        }
    }
    Ok(json!({"published": published, "removed": removed, "errors": errors}))
}

/// Sync in the background, after an owner changed what is listed.
pub fn sync_soon(srv: &Shared) {
    let srv = srv.clone();
    tokio::spawn(async move {
        if let Err(e) = sync(&srv).await {
            crate::admin::log("warning", format!("hub: listings: {e}"));
        }
    });
}

/// What this server has listed, for the admin's status.
pub fn status(s: &Store) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT kind, local, id, want, published_at, error FROM hub_listings ORDER BY kind, local",
    )?;
    let rows: Vec<Value> = q
        .query_map([], |r| {
            Ok(json!({"kind": r.get::<_, String>(0)?, "local": r.get::<_, String>(1)?,
                      "id": r.get::<_, String>(2)?, "want": r.get::<_, bool>(3)?,
                      "published_at": r.get::<_, i64>(4)?, "error": r.get::<_, Option<String>>(5)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!(rows))
}

// MARK: finding

/// Answers by query: when, and the checked entries.
type Cache = HashMap<String, (i64, Vec<Value>)>;

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// One checked listing as a directory entry, marked `how: "hub"`.
fn entry(l: &Listing, p: &Profile, hit: &Value) -> Value {
    let mut v = json!({
        "name": l.name, "description": l.description, "category": l.category,
        "tags": l.tags, "language": l.language, "members": l.members,
        "server": p.base_url(), "domain": l.domain, "company": p.company(),
        "verified": hit["verified"].as_bool().unwrap_or(false),
        "remote": true, "how": "hub", "listed_at": l.at,
    });
    if l.kind == "community" {
        v["space"] = json!(l.id);
        v["join_url"] = json!(l.url);
    } else {
        v["digest"] = json!(l.id);
        v["installs"] = json!(l.members);
        v["server"] = json!(l.url);
        if let Some(m) = &l.manifest {
            v["manifest"] = m.clone();
            v["handle"] = m["handle"].clone();
            v["commands"] = json!(m["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .take(50)
                .map(|c| json!({"name": c["name"], "description": c["description"]}))
                .collect::<Vec<_>>());
        }
    }
    v
}

/// Communities (`kind` `community`) or apps (`app`) other servers list on
/// the hub, matching `q`, `category`, `tag` and `language`: each checked
/// against its server's profile. Empty when the hub's directory isn't on
/// here or the hub doesn't answer.
pub async fn search(srv: &Shared, kind: &str, f: &HashMap<String, String>) -> Result<Vec<Value>> {
    ensure!(LISTING_KINDS.contains(&kind), "invalid: kind");
    if !srv.with_store(|s| Ok(on(s)))? {
        return Ok(vec![]);
    }
    let mut keys: Vec<&String> = f
        .keys()
        .filter(|k| matches!(k.as_str(), "q" | "category" | "tag" | "language"))
        .collect();
    keys.sort();
    let mut q = format!("kind={kind}");
    for k in keys {
        q.push_str(&format!("&{k}={}", crate::directory::enc(&f[k])));
    }
    let me = srv.with_store(|s| Ok(fed::settings(s).domain))?;
    let ck = format!("{me} {q}");
    if let Some((at, v)) = CACHE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|c| c.get(&ck).cloned()))
    {
        if now_ms() - at < CACHE_MS {
            return Ok(v);
        }
    }
    let body = call(
        srv,
        "GET",
        &format!("/listings?{q}"),
        None,
        Duration::from_secs(8),
    )
    .await?;
    let out = srv.with_store(|s| {
        let fst = fed::settings(s);
        let mut out = vec![];
        for hit in body["results"]
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_RESULTS)
        {
            let Ok(p) = checked_profile(s, &hit["profile"]) else {
                continue;
            };
            let Ok(l) = serde_json::from_value::<Listing>(hit["listing"].clone()) else {
                continue;
            };
            let Ok(k) = p.public() else { continue };
            if l.kind != kind
                || l.domain != p.domain
                || l.domain == me
                || l.verify(&k, now_ms()).is_err()
                || !fed::url_ok(&l.url)
                // Nothing that points into a private network unless the
                // admin listed it (security review item 8).
                || !fed::listable(&fst, &l.url)
                || !fed::listable(&fst, &p.base_url())
            {
                continue;
            }
            out.push(entry(&l, &p, hit));
        }
        Ok(out)
    })?;
    if let Ok(mut g) = CACHE.lock() {
        let c = g.get_or_insert_with(HashMap::new);
        if c.len() > 1000 {
            c.clear();
        }
        c.insert(ck, (now_ms(), out.clone()));
    }
    Ok(out)
}

/// Forget cached searches (after this server's own listings changed, and
/// in tests).
pub fn forget_cache() {
    if let Ok(mut g) = CACHE.lock() {
        *g = None;
    }
}
