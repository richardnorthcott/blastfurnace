// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases: the Tap.
//!
//! A release published on a forge (GitHub and Gitea `release` webhooks,
//! GitLab's Release Hook) or from here (`release_create`) becomes a
//! Release post with a `release` card: its version, a summary of its
//! notes, the changes merged since the connection's previous release
//! (linked to their posts) and its assets as links. Then, if the space
//! anchors (`forge_settings anchor_releases`, else whether any of its
//! threads was ever marked for anchoring), the release's thread is put in
//! the next anchoring batch; and if the space has a Scribe agent
//! (`forge_settings scribe`), a run is asked of it for a short
//! retrospective. Without one the retrospective is skipped.

use crate::forge::Ctx;
use crate::forge_flow::{
    agent_in, anchors, field, invalid, need_confirmed, note_id, pr_of_post, put_card, request_run,
    settings, with_ctx,
};
use crate::forge_write::{hook_target, send, ActionB, Call};
use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{Context, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Card, CardField, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forge_releases(
    hook TEXT NOT NULL,
    tag TEXT NOT NULL,
    post TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    draft INTEGER NOT NULL,
    changes INTEGER NOT NULL DEFAULT 0,
    published_at INTEGER NOT NULL,
    PRIMARY KEY(hook, tag)
);
"#;

/// A release as a forge reports it.
#[derive(Debug, Clone, Default)]
pub struct Release {
    pub repo: String,
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub url: String,
    /// (name, download link)
    pub assets: Vec<(String, String)>,
    /// Who published it, as the forge or Blastfurnace names them.
    pub by: String,
    pub draft: bool,
}

/// The first paragraph of release notes, as one line.
pub fn notes_summary(notes: &str) -> String {
    let para = notes
        .split("\n\n")
        .map(|p| {
            p.lines()
                .map(|l| l.trim().trim_start_matches('#').trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .find(|p| !p.is_empty())
        .unwrap_or_default();
    crate::forge::clip(&para, 300)
}

/// A change in a release: (post, label, title).
type Merged = (String, String, String);

/// The changes merged on this connection since its previous published
/// release: (post, label, title), oldest first, and that release's tag.
fn changes_since(s: &Store, hook: &str, tag: &str) -> Result<(Vec<Merged>, Option<String>)> {
    let prev: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT tag, published_at FROM srv_forge_releases WHERE hook = ?1 AND draft = 0 AND tag != ?2
             ORDER BY published_at DESC LIMIT 1",
            params![hook, tag],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let since = prev.as_ref().map(|p| p.1).unwrap_or(0);
    let posts: Vec<String> = s
        .conn()
        .prepare("SELECT post FROM srv_forge_merged WHERE hook = ?1 AND merged_at > ?2 ORDER BY merged_at, post")?
        .query_map(params![hook, since], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for p in posts {
        if let Some(pr) = pr_of_post(s, &p)? {
            out.push((pr.post, pr.label, pr.title));
        }
    }
    Ok((out, prev.map(|p| p.0)))
}

fn card(r: &Release, changes: &[Merged], prev: &Option<String>) -> Card {
    let mut fields: Vec<(String, String)> = vec![
        (
            "State".into(),
            if r.draft { "Draft" } else { "Published" }.into(),
        ),
        ("Version".into(), r.tag.clone()),
    ];
    if !r.name.is_empty() && r.name != r.tag {
        fields.push(("Name".into(), r.name.clone()));
    }
    fields.push(("Repository".into(), r.repo.clone()));
    let summary = notes_summary(&r.notes);
    if !summary.is_empty() {
        fields.push(("Notes".into(), summary));
    }
    fields.push((
        "Changes".into(),
        match prev {
            Some(p) => format!("{} since {p}", changes.len()),
            None => format!("{} (first release here)", changes.len()),
        },
    ));
    let link = !r.url.is_empty();
    let room = 20 - fields.len() - usize::from(link);
    let assets: Vec<&(String, String)> = r
        .assets
        .iter()
        .filter(|a| !a.1.is_empty())
        .take(5.min(room))
        .collect();
    let room = room - assets.len();
    let shown = if changes.len() > room {
        room.saturating_sub(1)
    } else {
        changes.len()
    };
    for (post, label, title) in changes.iter().take(shown) {
        fields.push((format!("Change {label}"), format!("{title} ({post})")));
    }
    if shown < changes.len() {
        fields.push((
            "More changes".into(),
            format!("and {} more (in the post)", changes.len() - shown),
        ));
    }
    for (name, url) in assets {
        fields.push((format!("Asset: {name}"), url.clone()));
    }
    if link {
        fields.push(("Link".into(), r.url.clone()));
    }
    Card {
        kind: "release".into(),
        title: crate::forge::clip(&format!("{} {}", r.repo, r.tag), 200),
        fields: fields
            .into_iter()
            .map(|(l, v)| CardField {
                label: crate::forge::clip(&l, 60),
                value: crate::forge::clip(&v, 500),
            })
            .collect(),
        actions: vec![],
    }
}

/// What publishing did beyond the post.
#[derive(Debug, Default)]
pub struct Published {
    pub post: String,
    pub anchored: bool,
    pub retrospective: Option<String>,
    pub changes: usize,
}

/// Snapshots the release's thread for anchoring.
fn anchor_post(cx: &mut Ctx, post: &str) -> Result<()> {
    use blastfurnace_proto::anchor;
    let upto = cx.store.last_seq()?;
    let ids = cx.store.thread_events(post, upto)?;
    let th = anchor::thread_hash(&ids);
    let lf = anchor::leaf(post, upto, &th);
    cx.store.conn().execute(
        "INSERT OR IGNORE INTO srv_anchor_leaves(post, upto_seq, space, thread, leaf, marked_by, marked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![post, upto, cx.space, hex::encode(th), hex::encode(lf), cx.bot.account, now_ms()],
    )?;
    crate::db::audit(
        cx.store,
        &cx.bot.account,
        "anchor_marked",
        &format!("{post} at {upto} (release)"),
    )?;
    Ok(())
}

/// After a release is published: anchor it and ask the Scribe.
fn tap(cx: &mut Ctx, r: &Release, out: &mut Published) -> Result<()> {
    if anchors(cx.store, cx.space)? {
        anchor_post(cx, &out.post)?;
        out.anchored = true;
        note_id(
            cx,
            &out.post,
            "This release record goes into the next anchoring batch".into(),
        )?;
    } else if settings(cx.store, cx.space)?.anchor_releases == Some(true) {
        let why = crate::proof_switch::of_space(cx.store, cx.space, None)?.why_off(cx.store);
        note_id(
            cx,
            &out.post,
            format!("This release record isn't anchored: {why}"),
        )?;
    }
    let scribe = agent_in(cx.store, cx.space, settings(cx.store, cx.space)?.scribe)?;
    if let Some(agent) = scribe {
        out.retrospective = Some(request_run(
            cx,
            &out.post,
            &agent,
            &format!(
                "please write a short retrospective of {} {}: what shipped (the changes above and their posts), what went well, what got in the way, and what to change next time. Reply in this thread.",
                r.repo, r.tag
            ),
            &format!("Retrospective for {} {}", r.repo, r.tag),
        )?);
    }
    Ok(())
}

/// Makes (or brings up to date) the Release post for a release.
pub(crate) fn publish(cx: &mut Ctx, r: &Release) -> Result<Option<Published>> {
    if r.tag.is_empty() {
        return Ok(None);
    }
    crate::forge_flow::record_merged(cx.store, cx.hook)?;
    let key = format!("{}@{}", r.repo, r.tag);
    if let Some(post) = cx.link("release", &key)? {
        // A draft made here, now published on the forge.
        if !r.draft && cx.card_label(&post)?.as_deref() == Some("Draft") {
            let raw: Option<String> = cx
                .store
                .conn()
                .query_row("SELECT card FROM posts WHERE id = ?1", [&post], |x| {
                    x.get(0)
                })
                .optional()?
                .flatten();
            if let Some(mut c) = raw.and_then(|x| serde_json::from_str::<Card>(&x).ok()) {
                if let Some(f) = c.fields.iter_mut().find(|f| f.label == "State") {
                    f.value = "Published".into();
                }
                put_card(cx, &post, c)?;
            }
            cx.store.conn().execute(
                "UPDATE srv_forge_releases SET draft = 0, published_at = ?3 WHERE hook = ?1 AND tag = ?2",
                params![cx.hook, r.tag, now_ms()],
            )?;
            note_id(cx, &post, format!("Published by {}", r.by))?;
            let mut out = Published {
                post,
                ..Default::default()
            };
            tap(cx, r, &mut out)?;
            return Ok(Some(out));
        }
        return Ok(None);
    }
    let (changes, prev) = changes_since(cx.store, cx.hook, &r.tag)?;
    let title = if r.name.is_empty() || r.name == r.tag {
        format!("{} {}", r.repo, r.tag)
    } else {
        format!("{} {}: {}", r.repo, r.tag, r.name)
    };
    let what = if r.draft { "drafted" } else { "published" };
    let mut body = if r.url.is_empty() {
        format!("{} {what} by {}", r.tag, r.by)
    } else {
        format!("[{}]({}) {what} by {}", r.tag, r.url, r.by)
    };
    if !r.notes.trim().is_empty() {
        body.push_str(&format!("\n\n{}", r.notes.trim()));
    }
    if !changes.is_empty() {
        body.push_str(&format!(
            "\n\n**Changes{}**\n",
            prev.as_ref()
                .map(|p| format!(" since {p}"))
                .unwrap_or_default()
        ));
        for (post, label, title) in &changes {
            body.push_str(&format!("\n- {label} {title} ({post})"));
        }
    }
    let c = card(r, &changes, &prev);
    let post = cx.create(
        "release",
        &key,
        PostType::Release,
        title,
        body,
        None,
        Some(c),
    )?;
    cx.store.conn().execute(
        "INSERT OR REPLACE INTO srv_forge_releases(hook, tag, post, name, url, draft, changes, published_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![cx.hook, r.tag, post, r.name, r.url, r.draft, changes.len() as i64, now_ms()],
    )?;
    let mut out = Published {
        post,
        changes: changes.len(),
        ..Default::default()
    };
    if !r.draft {
        tap(cx, r, &mut out)?;
    }
    Ok(Some(out))
}

// MARK: Making a release

/// The call that makes a release on the forge.
#[allow(clippy::too_many_arguments)]
pub fn release_plan(
    forge: &str,
    api: &str,
    repo: &str,
    tag: &str,
    name: &str,
    notes: &str,
    draft: bool,
    target: Option<&str>,
) -> Result<Call> {
    if forge == "gitlab" {
        anyhow::ensure!(!draft, "invalid: GitLab has no draft releases");
        let mut body = json!({ "tag_name": tag, "name": if name.is_empty() { tag } else { name }, "description": notes });
        if let Some(t) = target {
            body["ref"] = json!(t);
        }
        return Ok(Call {
            method: "POST",
            url: format!(
                "{api}/projects/{}/releases",
                crate::forge_write::gitlab_project(repo)
            ),
            body,
        });
    }
    if forge == crate::forge_gitcafe::FORGE {
        anyhow::ensure!(
            !draft,
            "invalid: GitCafe doesn't tell the server when a draft is published; publish it now, or draft it on GitCafe"
        );
        let mut body = json!({
            "tagName": tag,
            "name": if name.is_empty() { tag } else { name },
            "body": notes,
        });
        if let Some(t) = target {
            body["targetCommitish"] = json!(t);
        }
        return Ok(Call {
            method: "POST",
            url: format!("{api}/repos/{repo}/releases"),
            body,
        });
    }
    let mut body = json!({
        "tag_name": tag,
        "name": if name.is_empty() { tag } else { name },
        "body": notes,
        "draft": draft,
        "prerelease": false,
    });
    if let Some(t) = target {
        body["target_commitish"] = json!(t);
    }
    Ok(Call {
        method: "POST",
        url: format!("{api}/repos/{repo}/releases"),
        body,
    })
}

#[derive(Deserialize)]
struct CreateB {
    space: String,
    repo: String,
    tag: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    draft: Option<bool>,
    /// The branch or commit the tag is made at, if it doesn't exist yet.
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    confirmed: Option<bool>,
}

fn valid_tag(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 100
        && !t.starts_with('-')
        && !t.contains("..")
        && t.bytes()
            .all(|b| b.is_ascii_graphic() && !b"~^:?*[\\".contains(&b))
}

async fn create(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<CreateB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let tag = b.tag.trim().to_string();
    if !valid_tag(&tag) {
        return Err(invalid("invalid: that isn't a tag name a forge takes"));
    }
    let name = b.name.clone().unwrap_or_default().trim().to_string();
    let draft = b.draft.unwrap_or(false);
    let target = b.target.clone().filter(|t| !t.trim().is_empty());
    let (s2, a2, space, repo, notes, t2) = (
        srv.clone(),
        a.account.clone(),
        b.space.clone(),
        b.repo.trim().to_string(),
        b.notes.clone().unwrap_or_default(),
        tag.clone(),
    );
    let (t, notes) = blocking(move || {
        s2.with_store(|s| {
            s.role(&space, &a2)?.context("not found")?;
            let hooks: Vec<(String, String)> = s
                .conn()
                .prepare("SELECT id, forge FROM srv_hooks WHERE space = ?1 AND repo = ?2 ORDER BY created_at")?
                .query_map(params![space, repo], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let hook = match hooks.iter().find(|h| h.1 != "radicle") {
                Some(h) => h.0.clone(),
                None if !hooks.is_empty() => anyhow::bail!("invalid: Radicle has no releases; tag with git and push to the seed"),
                None => anyhow::bail!("invalid: no forge connection for {repo} in that space"),
            };
            let t = hook_target(s, &a2, &hook, &repo)?;
            let key = format!("{repo}@{t2}");
            let exists: Option<i64> = s
                .conn()
                .query_row(
                    "SELECT 1 FROM srv_forge_links WHERE hook = ?1 AND kind = 'release' AND key = ?2",
                    params![hook, key],
                    |r| r.get(0),
                )
                .optional()?;
            anyhow::ensure!(exists.is_none(), "invalid: {repo} {t2} is already released here");
            anyhow::ensure!(notes.len() <= 60_000, "invalid: those notes are too long");
            Ok((t, crate::guard::outbound(s, notes.trim())))
        })
    })
    .await?;
    let notes = if t.personal || notes.is_empty() {
        notes
    } else {
        format!("{notes}\n\n*Published by {} from Blastfurnace*", t.who)
    };
    let plan = release_plan(
        &t.forge,
        &t.api,
        &t.repo,
        &tag,
        &name,
        &notes,
        draft,
        target.as_deref(),
    )
    .map_err(|e| invalid(e.to_string()))?;
    let mut ab = ActionB::new("release_create");
    ab.confirmed = b.confirmed;
    need_confirmed(
        &ab,
        &format!(
            "{} release {tag} of {} on the forge makes its tag and release there",
            if draft { "drafting" } else { "publishing" },
            t.repo
        ),
    )?;
    let out = send(&t, &plan).await?;
    let url = out["html_url"]
        .as_str()
        .or(out["_links"]["self"].as_str())
        .unwrap_or("")
        .to_string();
    let (s2, a2, hook) = (srv.clone(), a.account.clone(), t.hook.clone());
    let rel = Release {
        repo: t.repo.clone(),
        tag: tag.clone(),
        name,
        notes,
        url: url.clone(),
        assets: vec![],
        by: t.who.clone(),
        draft,
    };
    let personal = t.personal;
    let p = blocking(move || {
        with_ctx(&s2, &hook, |cx| {
            let p = publish(cx, &rel)?.context("the release post wasn't made")?;
            crate::db::audit(
                cx.store,
                &a2,
                "forge_write",
                &format!(
                    "release {} of {} ({} token)",
                    rel.tag,
                    rel.repo,
                    if personal { "own" } else { "connection" }
                ),
            )?;
            Ok(p)
        })
    })
    .await?;
    Ok(Json(json!({
        "ok": true,
        "post": p.post,
        "tag": tag,
        "url": url,
        "draft": draft,
        "changes": p.changes,
        "anchored": p.anchored,
        "retrospective": p.retrospective,
        "as": if personal { "you" } else { "the connection" },
    })))
}

// MARK: The list

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    repo: Option<String>,
}

/// Releases in the spaces `account` is in, newest first.
pub fn list(s: &Store, account: &str, space: Option<&str>, repo: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT r.post, h.space, coalesce(h.repo, ''), r.tag, r.name, r.url, r.draft, r.changes, r.published_at, p.card
         FROM srv_forge_releases r JOIN srv_hooks h ON h.id = r.hook
         JOIN members m ON m.space = h.space AND m.account = ?1
         JOIN posts p ON p.id = r.post AND p.deleted = 0
         WHERE (?2 IS NULL OR h.space = ?2) AND (?3 IS NULL OR h.repo = ?3)
         ORDER BY r.published_at DESC LIMIT 200",
    )?;
    let rows = q.query_map(params![account, space, repo], |r| {
        let card: Option<String> = r.get(9)?;
        let card: Option<Card> = card.and_then(|c| serde_json::from_str(&c).ok());
        Ok(json!({
            "post": r.get::<_, String>(0)?,
            "space": r.get::<_, String>(1)?,
            "repo": r.get::<_, String>(2)?,
            "tag": r.get::<_, String>(3)?,
            "name": r.get::<_, String>(4)?,
            "url": r.get::<_, String>(5)?,
            "draft": r.get::<_, bool>(6)?,
            "changes": r.get::<_, i64>(7)?,
            "published_at": r.get::<_, i64>(8)?,
            "notes": field(&card, "Notes"),
        }))
    })?;
    Ok(json!(rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space = q.space.as_deref().filter(|x| !x.is_empty());
                if let Some(sp) = space {
                    s.role(sp, &a.account)?.context("not found")?;
                }
                list(
                    s,
                    &a.account,
                    space,
                    q.repo.as_deref().filter(|x| !x.is_empty()),
                )
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/forge/releases", get(list_route).post(create))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_and_plans() {
        assert_eq!(
            notes_summary("## What's new\n\nFaster search.\nNew icons.\n\n## Fixes\n- a"),
            "What's new"
        );
        assert_eq!(
            notes_summary("\n\n  \n\nFaster search.\nNew icons."),
            "Faster search. New icons."
        );
        let c = release_plan(
            "gitea",
            "https://g/api/v1",
            "o/r",
            "v1.2",
            "",
            "Notes",
            true,
            None,
        )
        .unwrap();
        assert_eq!(c.url, "https://g/api/v1/repos/o/r/releases");
        assert_eq!(
            c.body,
            json!({"tag_name": "v1.2", "name": "v1.2", "body": "Notes", "draft": true, "prerelease": false})
        );
        let c = release_plan(
            "gitlab",
            "https://g/api/v4",
            "g/p",
            "v1",
            "One",
            "N",
            false,
            Some("main"),
        )
        .unwrap();
        assert_eq!(c.url, "https://g/api/v4/projects/g%2Fp/releases");
        assert_eq!(
            c.body,
            json!({"tag_name": "v1", "name": "One", "description": "N", "ref": "main"})
        );
        assert!(release_plan("gitlab", "a", "g/p", "v1", "", "", true, None).is_err());
        assert!(valid_tag("v1.2.3"));
        assert!(!valid_tag("v1 2"));
        assert!(!valid_tag("-v"));
        assert!(!valid_tag("a..b"));
    }
}
