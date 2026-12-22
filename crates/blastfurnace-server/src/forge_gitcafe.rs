// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GitCafe (<https://git.cafe>) as a forge (feature `forge.gitcafe`).
//!
//! The other forge modules hand over to this one where GitCafe differs:
//!
//! - **Deliveries** ([`webhook`]). GitCafe makes the signing secret, so a
//!   connection takes nothing until a space admin gives it that secret
//!   (`PUT /v1/hooks/{id}/secret`). The signature covers the timestamp and
//!   the body; old timestamps, other repositories and repeated events are
//!   refused or ignored. Deliveries come in any order, so what a pull
//!   request or issue looks like is kept with its `version`
//!   (`srv_gitcafe_items`) and an older one changes nothing.
//! - **Names.** A delivery names people by id only. With a token on the
//!   connection the server reads the author from the API; without one a
//!   note says "someone on GitCafe".
//! - **Merging** ([`merge`]). The head the thread showed (or the app sent)
//!   must still be the head. Each merge is written down with its request id
//!   before it is sent, so asking again after a lost answer repeats the same
//!   request. GitCafe may answer "accepted": the pull request then shows
//!   Merging until the operation, or the pull request, says how it ended.
//! - **Checks** are read from the API: GitCafe sends `ci.run_updated` for
//!   Buildkite only.
//!
//! Tokens go to git.cafe only (debug builds: also a stand-in on this
//! machine), never through a redirect, and are cut out of any error.

use crate::forge::{clip, forge_card, Ctx};
use crate::forge_flow::with_ctx;
use crate::forge_prs::{set_checks, set_mergeable, set_review, PrInfo};
use crate::forge_write::{gitlab_project as enc, target, ActionB, Call, Target};
use crate::outbound::{self, Lan};
use crate::{blocking, db, ApiError, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::put;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Op, PostState, PostType};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const FORGE: &str = "gitcafe";
/// Where GitCafe is, unless a debug build is given a stand-in.
pub const HOME: &str = "https://git.cafe";

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_gitcafe_seen(
    hook TEXT NOT NULL,
    event TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(hook, event)
);
CREATE TABLE IF NOT EXISTS srv_gitcafe_items(
    hook TEXT NOT NULL,
    kind TEXT NOT NULL,
    number INTEGER NOT NULL,
    post TEXT NOT NULL,
    version INTEGER,
    title TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL,
    draft INTEGER NOT NULL DEFAULT 0,
    head TEXT NOT NULL DEFAULT '',
    base TEXT NOT NULL DEFAULT '',
    target TEXT NOT NULL DEFAULT '',
    review_at TEXT NOT NULL DEFAULT '',
    checked_at INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL,
    PRIMARY KEY(hook, kind, number)
);
CREATE INDEX IF NOT EXISTS srv_gitcafe_items_post ON srv_gitcafe_items(post);
CREATE TABLE IF NOT EXISTS srv_gitcafe_runs(
    hook TEXT NOT NULL,
    run TEXT NOT NULL,
    sha TEXT NOT NULL,
    version INTEGER NOT NULL,
    state TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(hook, run)
);
CREATE TABLE IF NOT EXISTS srv_gitcafe_people(
    actor TEXT PRIMARY KEY,
    handle TEXT NOT NULL,
    bot INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_gitcafe_merges(
    id TEXT PRIMARY KEY,
    hook TEXT NOT NULL,
    post TEXT NOT NULL,
    number INTEGER NOT NULL,
    account TEXT NOT NULL,
    strategy TEXT NOT NULL,
    version INTEGER NOT NULL,
    head TEXT NOT NULL,
    base TEXT NOT NULL,
    target TEXT NOT NULL,
    operation TEXT,
    state TEXT NOT NULL,
    reason TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_gitcafe_merges_pr ON srv_gitcafe_merges(hook, number, state);
"#;

/// The events to choose when making the webhook.
pub const EVENTS: [&str; 18] = [
    "issue.created",
    "issue.updated",
    "issue.closed",
    "issue.reopened",
    "issue.comment_created",
    "pull.created",
    "pull.updated",
    "pull.closed",
    "pull.reopened",
    "pull.drafted",
    "pull.ready",
    "pull.synchronized",
    "pull.merged",
    "pull.review_submitted",
    "pull.review_dismissed",
    "pull.comment_created",
    "ci.run_updated",
    "git.push",
];

/// A delivery's timestamp may be this far from now.
const WINDOW_SECS: i64 = 300;
/// GitCafe's own texts are at most 64 KiB each.
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_ANSWER: usize = 2 * 1024 * 1024;
/// GitCafe redelivers for 30 days; ids are remembered a little longer.
const SEEN_MS: i64 = 45 * 86_400_000;
/// When to give up on hearing how a merge ended.
const LOST_MS: i64 = 24 * 3_600_000;
/// Reads before a delivery is answered must fit GitCafe's 10 seconds.
const PRE_READ: Duration = Duration::from_secs(4);

fn invalid(m: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, m.into())
}

// MARK: Addresses

/// Whether tokens may go there: git.cafe over https, and in debug builds a
/// stand-in on this machine.
fn home_ok(u: &reqwest::Url) -> bool {
    let host = u.host_str().unwrap_or("");
    (u.scheme() == "https" && host == "git.cafe" && u.port().is_none())
        || (cfg!(debug_assertions) && matches!(host, "127.0.0.1" | "localhost" | "[::1]"))
}

/// Whether a web address is GitCafe itself.
pub(crate) fn is_home(web: &str) -> bool {
    reqwest::Url::parse(web).is_ok_and(|u| home_ok(&u) && u.path() == "/")
}

/// `https://git.cafe/owner/repo`, checked: (address, `owner/repo`).
pub fn checked_repo(url: &str) -> Result<(String, String)> {
    let bad = || {
        anyhow::anyhow!(
            "invalid: a GitCafe connection needs the repository's address, {HOME}/owner/repo"
        )
    };
    let u = reqwest::Url::parse(url.trim()).map_err(|_| bad())?;
    ensure!(
        home_ok(&u)
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none(),
        bad()
    );
    let path = u.path().trim_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = path.split('/').collect();
    ensure!(
        parts.len() == 2
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.len() <= 100
                    && !matches!(*p, "." | "..")
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            }),
        bad()
    );
    Ok((
        format!("{}/{path}", u.origin().ascii_serialization()),
        path.to_string(),
    ))
}

fn web_of(api: &str) -> &str {
    api.strip_suffix("/api").unwrap_or(api)
}

fn page(web: &str, repo: &str, pr: bool, number: i64) -> String {
    let kind = if pr { "pull" } else { "issues" };
    format!("{web}/{repo}/{kind}/{number}")
}

fn item_url(t: &Target) -> String {
    let kind = if t.pr { "pulls" } else { "issues" };
    format!("{}/repos/{}/{kind}/{}", t.api, t.repo, t.number)
}

// MARK: Calling the API

/// A call that didn't work. Status 0: no answer, so what it did isn't known.
#[derive(Debug)]
pub(crate) struct Refused {
    status: u16,
    code: String,
    detail: String,
    wait: Option<u64>,
}

impl Refused {
    /// The call may have gone through all the same (or wasn't looked at).
    fn unsure(&self) -> bool {
        self.status == 0 || self.status >= 500 || matches!(self.status, 408 | 425 | 429)
    }
}

impl From<Refused> for ApiError {
    fn from(r: Refused) -> Self {
        let text = match (&r.detail, r.status) {
            (d, 404) => format!("{d} (it isn't there, or this token can't see it)"),
            (d, _) => d.clone(),
        };
        let code = match r.status {
            401 | 403 => StatusCode::FORBIDDEN,
            404 => StatusCode::NOT_FOUND,
            429 => {
                return ApiError(
                    StatusCode::TOO_MANY_REQUESTS,
                    match r.wait {
                        Some(n) => {
                            format!("slow down: GitCafe takes no more calls for {n} seconds")
                        }
                        None => "slow down: GitCafe takes no more calls just now".into(),
                    },
                )
            }
            400..=499 => StatusCode::BAD_REQUEST,
            _ => StatusCode::BAD_GATEWAY,
        };
        if r.status == 0 {
            return ApiError(code, format!("the forge didn't answer: {text}"));
        }
        ApiError(
            code,
            format!("the forge refused that ({}): {text}", r.status),
        )
    }
}

async fn once(t: &Target, c: &Call) -> Result<Value, Refused> {
    let lost = |detail: String| Refused {
        status: 0,
        code: String::new(),
        detail,
        wait: None,
    };
    let dev = cfg!(debug_assertions);
    let lan = Lan::default();
    let url = outbound::check_url(&c.url, dev, &lan)
        .ok()
        .filter(home_ok)
        .ok_or_else(|| Refused {
            status: 400,
            code: String::new(),
            detail: "GitCafe is only reached at git.cafe".into(),
            wait: None,
        })?;
    let http = outbound::client(&url, dev, &lan, Duration::from_secs(20))
        .await
        .map_err(|_| lost("GitCafe couldn't be reached".into()))?;
    let method = reqwest::Method::from_bytes(c.method.as_bytes()).expect("known method");
    let mut auth =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", t.token)).map_err(|_| {
            Refused {
                status: 401,
                code: String::new(),
                detail: "that token can't be sent".into(),
                wait: None,
            }
        })?;
    auth.set_sensitive(true);
    let mut req = http
        .request(method, url)
        .header("authorization", auth)
        .header("accept", "application/json")
        .header(
            "user-agent",
            concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")),
        );
    if !c.body.is_null() {
        req = req.json(&c.body);
    }
    // The error's own text could name the address; say less.
    let r = req.send().await.map_err(|e| {
        lost(
            if e.is_timeout() {
                "it took too long"
            } else {
                "the connection failed"
            }
            .into(),
        )
    })?;
    let status = r.status().as_u16();
    let after = r
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    if (300..400).contains(&status) {
        return Err(Refused {
            status: 400,
            code: String::new(),
            detail: "GitCafe sent the server to another address, which it doesn't follow with a token; check the repository's address".into(),
            wait: None,
        });
    }
    let out = outbound::json_capped(r, MAX_ANSWER).await;
    if (200..300).contains(&status) {
        return Ok(out);
    }
    let said = out["detail"]
        .as_str()
        .or(out["title"].as_str())
        .unwrap_or("")
        .replace(&t.token, "[token]");
    Err(Refused {
        status,
        code: out["code"].as_str().unwrap_or("").to_string(),
        detail: clip(&said, 300),
        wait: after.or(out["retry_after_seconds"].as_u64()),
    })
}

/// One call; a read that is told to wait a moment waits and asks once more.
async fn call(t: &Target, c: &Call) -> Result<Value, Refused> {
    match once(t, c).await {
        Err(r) if r.status == 429 && c.method == "GET" && r.wait.unwrap_or(9) <= 2 => {
            tokio::time::sleep(Duration::from_secs(r.wait.unwrap_or(1).max(1))).await;
            once(t, c).await
        }
        r => r,
    }
}

async fn get(t: &Target, url: String) -> Result<Value, Refused> {
    call(
        t,
        &Call {
            method: "GET",
            url,
            body: Value::Null,
        },
    )
    .await
}

/// Reads the pull request or issue, and checks it is in the repository this
/// connection is for (a name can be given to another repository).
async fn read_item(t: &Target) -> Result<Value, Refused> {
    let v = get(t, item_url(t)).await?;
    if let (Some(want), Some(got)) = (t.repo_id.as_deref(), v["repoId"].as_str()) {
        if want != got {
            return Err(Refused {
                status: 400,
                code: String::new(),
                detail: format!(
                    "{} is now another repository on GitCafe; disconnect and connect it again",
                    t.repo
                ),
                wait: None,
            });
        }
    }
    Ok(v)
}

/// [`crate::forge_write::send`] for GitCafe. A body whose
/// `expectedVersion` is null gets the item's version, read first; if it
/// changes in between, once more.
pub(crate) async fn send(t: &Target, c: &Call) -> Result<Value, ApiError> {
    if !c.body.get("expectedVersion").is_some_and(Value::is_null) {
        return Ok(call(t, c).await?);
    }
    let mut again = true;
    loop {
        let mut body = c.body.clone();
        body["expectedVersion"] = read_item(t).await?["version"].clone();
        let r = call(
            t,
            &Call {
                method: c.method,
                url: c.url.clone(),
                body,
            },
        )
        .await;
        match r {
            Err(e) if again && e.status == 409 && e.code == "VERSION_MISMATCH" => again = false,
            r => return Ok(r?),
        }
    }
}

/// Every item of a cursor-paged list (at most 2000).
async fn pages(t: &Target, url: &str) -> Result<Vec<Value>, Refused> {
    let mut out = vec![];
    let mut after = String::new();
    for _ in 0..20 {
        let v = get(t, format!("{url}?limit=100{after}")).await?;
        out.extend(v["items"].as_array().cloned().unwrap_or_default());
        match v["next"].as_str() {
            Some(n) => after = format!("&after={}", enc(n)),
            None => break,
        }
    }
    Ok(out)
}

// MARK: Comment, close, reopen, label

/// The call for a simple action; `send` fills in the version.
pub(crate) fn plan(t: &Target, action: &str, b: &Value) -> Result<Call> {
    let item = item_url(t);
    let (method, url, body) = match action {
        "comment" => (
            "POST",
            format!("{item}/comments/"),
            json!({ "body": b["body"] }),
        ),
        "close" | "reopen" => (
            "POST",
            format!("{item}/{action}"),
            json!({ "expectedVersion": null }),
        ),
        "label" => (
            "PUT",
            format!("{item}/labels"),
            json!({ "names": b["labels"] }),
        ),
        other => {
            anyhow::bail!("invalid: action is comment, close, reopen or label, not {other}")
        }
    };
    Ok(Call { method, url, body })
}

/// Makes a [`plan`]ned call. Labels are sent as the whole set, by id: the
/// repository's labels and the item's own are read first.
pub(crate) async fn act(t: &Target, c: &Call) -> Result<Value, ApiError> {
    let mut out = match c.body["names"].as_array() {
        Some(names) => label(t, c, names).await?,
        None => send(t, c).await?,
    };
    if !out.is_object() {
        out = json!({});
    }
    out["html_url"] = json!(page(web_of(&t.api), &t.repo, t.pr, t.number));
    Ok(out)
}

async fn label(t: &Target, c: &Call, names: &[Value]) -> Result<Value, ApiError> {
    let known = pages(t, &format!("{}/repos/{}/labels", t.api, t.repo)).await?;
    let mut add = vec![];
    for n in names.iter().filter_map(Value::as_str) {
        let id = known
            .iter()
            .find(|l| {
                l["name"]
                    .as_str()
                    .is_some_and(|x| x.to_lowercase() == n.to_lowercase())
            })
            .and_then(|l| l["id"].as_str());
        match id {
            Some(id) => add.push(id.to_string()),
            None => {
                return Err(invalid(format!(
                    "invalid: {} has no label {n:?} on GitCafe; make it there first",
                    t.repo
                )))
            }
        }
    }
    let mut again = true;
    loop {
        let version = read_item(t).await?["version"].clone();
        let mut ids: Vec<String> = pages(t, &c.url)
            .await?
            .iter()
            .filter_map(|l| l["id"].as_str().map(str::to_string))
            .collect();
        for a in &add {
            if !ids.contains(a) {
                ids.push(a.clone());
            }
        }
        let r = call(
            t,
            &Call {
                method: c.method,
                url: c.url.clone(),
                body: json!({ "expectedVersion": version, "labelIds": ids }),
            },
        )
        .await;
        match r {
            Err(e) if again && e.status == 409 => again = false,
            r => return Ok(r?),
        }
    }
}

// MARK: What a pull request or issue looks like

/// A pull request or issue as a delivery or the API shows it. Deliveries
/// may leave fields out.
#[derive(Debug, Default, Clone, PartialEq)]
struct Snap {
    number: i64,
    version: Option<i64>,
    title: String,
    body: String,
    /// open, merged or closed.
    state: Option<String>,
    draft: Option<bool>,
    author: Option<String>,
    source: String,
    target: String,
    head: String,
    base: String,
    /// Who closed or merged it, from the API.
    by: Option<String>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn snap(v: &Value) -> Snap {
    let state = v["state"].as_str().or(v["stateType"].as_str());
    let id = |v: &Value| v.as_str().map(str::to_string);
    Snap {
        number: v["number"].as_i64().unwrap_or(0),
        version: v["version"].as_i64(),
        title: text(&v["title"]),
        body: text(&v["description"]),
        state: state.map(|s| {
            match s {
                "merged" => "merged",
                "closed" | "completed" | "canceled" => "closed",
                _ => "open",
            }
            .to_string()
        }),
        draft: v["draft"].as_bool(),
        author: id(&v["author"]["actorId"]).or_else(|| id(&v["authorActorId"])),
        source: text(&v["sourceBranch"]),
        target: text(&v["targetBranch"]),
        head: text(&v["headOid"]),
        base: text(&v["observedBaseOid"]),
        by: id(&v["mergedByActorId"]).or_else(|| id(&v["closedByActorId"])),
    }
}

/// What `forge_prs` needs to know before merging or reviewing.
pub(crate) fn info(v: &Value) -> PrInfo {
    let s = snap(v);
    let draft = s.draft.unwrap_or(false);
    PrInfo {
        state: s.state.unwrap_or_else(|| "closed".into()),
        mergeable: draft.then_some(false),
        why: if draft {
            "it's a draft".into()
        } else {
            String::new()
        },
        head_ref: s.source,
        head_sha: s.head,
        base_ref: s.target,
        same_repo: !v["isCrossFork"].as_bool().unwrap_or(false),
        rebasing: false,
        merge_error: String::new(),
    }
}

#[derive(Debug, Default, Clone)]
struct Item {
    post: String,
    version: Option<i64>,
    title: String,
    state: String,
    draft: bool,
    head: String,
    base: String,
    target: String,
    review_at: String,
}

fn item(s: &Store, hook: &str, kind: &str, number: i64) -> Result<Option<Item>> {
    Ok(s.conn()
        .query_row(
            "SELECT post, version, title, state, draft, head, base, target, review_at
             FROM srv_gitcafe_items WHERE hook = ?1 AND kind = ?2 AND number = ?3",
            params![hook, kind, number],
            |r| {
                Ok(Item {
                    post: r.get(0)?,
                    version: r.get(1)?,
                    title: r.get(2)?,
                    state: r.get(3)?,
                    draft: r.get(4)?,
                    head: r.get(5)?,
                    base: r.get(6)?,
                    target: r.get(7)?,
                    review_at: r.get(8)?,
                })
            },
        )
        .optional()?)
}

fn save(s: &Store, hook: &str, kind: &str, number: i64, i: &Item) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_gitcafe_items(hook, kind, number, post, version, title, state, draft, head, base, target, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(hook, kind, number) DO UPDATE SET post = excluded.post, version = excluded.version,
            title = excluded.title, state = excluded.state, draft = excluded.draft, head = excluded.head,
            base = excluded.base, target = excluded.target, at = excluded.at",
        params![
            hook, kind, number, i.post, i.version, i.title, i.state, i.draft, i.head, i.base,
            i.target, now_ms()
        ],
    )?;
    Ok(())
}

/// Remembers the handle of an author the API named.
fn learn(s: &Store, author: &Value) -> Result<()> {
    let handle = author["handle"].as_str().or(author["login"].as_str());
    if let (Some(id), Some(h)) = (author["actorId"].as_str(), handle) {
        if !h.is_empty() {
            s.conn().execute(
                "INSERT INTO srv_gitcafe_people(actor, handle, bot, at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(actor) DO UPDATE SET handle = excluded.handle, bot = excluded.bot, at = excluded.at",
                params![id, clip(h, 100), author["bot"].as_bool().unwrap_or(false), now_ms()],
            )?;
        }
    }
    Ok(())
}

/// The last characters of an id, to tell two unnamed people apart.
fn short(id: &str) -> String {
    let tail: Vec<char> = id.chars().filter(char::is_ascii_alphanumeric).collect();
    tail[tail.len().saturating_sub(6)..].iter().collect()
}

fn known(s: &Store, actor: &str) -> Result<Option<(String, bool)>> {
    Ok(s.conn()
        .query_row(
            "SELECT handle, bot FROM srv_gitcafe_people WHERE actor = ?1",
            [actor],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Who an actor id is, for a note.
fn name(s: &Store, actor: Option<&str>) -> Result<String> {
    let Some(id) = actor.filter(|a| !a.is_empty()) else {
        return Ok("someone on GitCafe".into());
    };
    Ok(match known(s, id)? {
        Some((h, _)) => h,
        None => format!("someone on GitCafe (id …{})", short(id)),
    })
}

/// Counts someone's activity for the pull request's heat.
fn seen_by(s: &Store, post: &str, kind: &str, actor: Option<&str>) -> Result<()> {
    let Some(id) = actor else { return Ok(()) };
    let (who, bot) = known(s, id)?.unwrap_or_else(|| (id.to_string(), false));
    crate::forge_heat::record(s, post, kind, &who, bot, now_ms())
}

/// Where a connection's items are.
struct Place<'a> {
    web: &'a str,
    repo: &'a str,
}

/// Brings a pull request's post up to a snapshot of it, or makes the post.
/// Each difference from what the post shows is noted once, so deliveries
/// that were lost or came in the wrong order don't matter; an older
/// snapshot changes nothing. `fresh`: just read from the API. Answers the
/// post.
fn observe_pull(
    cx: &mut Ctx,
    at: &Place,
    sn: &Snap,
    actor: Option<&str>,
    event: &str,
    fresh: bool,
) -> Result<Option<String>> {
    if sn.number <= 0 {
        return Ok(None);
    }
    let key = format!("{}#{}", at.repo, sn.number);
    let old = item(cx.store, cx.hook, "pr", sn.number)?;
    let Some(post) = cx.link("pr", &key)? else {
        if sn.title.is_empty() {
            return Ok(None);
        }
        return make_pull(cx, at, sn, &key, actor, event).map(Some);
    };
    let old = old.unwrap_or_else(|| Item {
        state: "open".into(),
        ..Default::default()
    });
    if let (Some(new), Some(had)) = (sn.version, old.version) {
        if new < had || (new == had && !fresh && event != "pull.synchronized") {
            return Ok(Some(post));
        }
    }
    let mut it = Item {
        post: post.clone(),
        version: sn.version.or(old.version),
        ..old.clone()
    };
    let settled = old.state == "merged";
    if !sn.title.is_empty() && sn.title != old.title {
        it.title = sn.title.clone();
        cx.apply(Op::PostEdit {
            post: post.clone(),
            title: Some(clip(&format!("{key}: {}", sn.title), 290)),
            body: None,
            card: None,
        })?;
    }
    if !sn.target.is_empty() && sn.target != old.target {
        it.target = sn.target.clone();
        if !old.target.is_empty() {
            if let Some(pr) = crate::forge_flow::pr_of_post(cx.store, &post)? {
                if let Some(mut card) = pr.card {
                    if let Some(f) = card.fields.iter_mut().find(|f| f.label == "Branch") {
                        f.value = format!("{} → {}", pr.head, sn.target);
                        crate::forge_flow::put_card(cx, &post, card)?;
                    }
                }
            }
            cx.note(&post, format!("Its base is now `{}`", sn.target))?;
        }
    }
    if !sn.base.is_empty() {
        it.base = sn.base.clone();
    }
    if !sn.head.is_empty() && sn.head != old.head && !settled {
        it.head = sn.head.clone();
        cx.set_link("pr", &key, &post, Some(&sn.head))?;
        set_checks(cx.store, &post, run_checks(cx.store, cx.hook, &sn.head)?)?;
        set_mergeable(cx.store, &post, None)?;
        let change = cx.follow_change(at.repo, &post, &sn.head)?;
        let sha = sn.head.get(..10).unwrap_or(&sn.head);
        let who = if event == "pull.synchronized" {
            seen_by(cx.store, &post, "push", actor)?;
            format!("{} pushed new commits", name(cx.store, actor)?)
        } else {
            "New commits were pushed".into()
        };
        cx.note(&post, format!("{who}; head is now `{sha}`{change}"))?;
    }
    if let Some(d) = sn.draft.filter(|d| *d != old.draft) {
        it.draft = d;
        let who = if matches!(event, "pull.drafted" | "pull.ready") {
            format!("{} marked it", name(cx.store, actor)?)
        } else {
            "It is now".into()
        };
        let what = if d { "a draft" } else { "ready for review" };
        cx.note(&post, format!("{who} {what}"))?;
    }
    if let Some(st) = sn.state.as_deref().filter(|s| *s != old.state && !settled) {
        it.state = st.into();
        let who = match event {
            "pull.merged" | "pull.closed" | "pull.reopened" => actor,
            _ => sn.by.as_deref(),
        };
        pull_state(cx, &post, st, &it.target, who)?;
    }
    save(cx.store, cx.hook, "pr", sn.number, &it)?;
    Ok(Some(post))
}

fn pull_state(cx: &mut Ctx, post: &str, st: &str, into: &str, who: Option<&str>) -> Result<()> {
    let by = name(cx.store, who)?;
    match st {
        "merged" => {
            // Merged from Blastfurnace: the post already says so.
            if cx.card_label(post)?.as_deref() == Some("Merged") {
                return Ok(());
            }
            cx.note(post, format!("Merged into `{into}` by {by}"))?;
            cx.state(post, PostState::Resolved)?;
            cx.card_state(post, "Merged", false)?;
            crate::forge_tasks::on_pr(cx, post, &[], crate::forge_tasks::Moment::Merge)?;
            Ok(())
        }
        "closed" => {
            cx.note(post, format!("Closed without merging by {by}"))?;
            cx.state(post, PostState::Resolved)?;
            cx.card_state(post, "Closed", false)
        }
        _ => {
            cx.note(post, format!("Reopened by {by}"))?;
            cx.state(post, PostState::Open)?;
            cx.card_state(post, "Open", true)
        }
    }
}

fn make_pull(
    cx: &mut Ctx,
    at: &Place,
    sn: &Snap,
    key: &str,
    actor: Option<&str>,
    event: &str,
) -> Result<String> {
    let author = sn
        .author
        .as_deref()
        .or(actor.filter(|_| event == "pull.created"));
    let author = name(cx.store, author)?;
    let url = page(at.web, at.repo, true, sn.number);
    let draft = sn.draft.unwrap_or(false);
    let card = forge_card(
        "pull_request",
        key,
        &url,
        vec![
            ("Repository", at.repo.to_string()),
            ("Author", author.clone()),
            ("Branch", format!("{} → {}", sn.source, sn.target)),
        ],
        true,
    );
    let post = cx.create(
        "pr",
        key,
        PostType::Change,
        format!("{key}: {}", sn.title),
        format!(
            "**{author}** opened [{key}]({url}) on GitCafe{} · `{}` → `{}`\n\n{}",
            if draft { " as a draft" } else { "" },
            sn.source,
            sn.target,
            sn.body
        ),
        Some(&sn.head).filter(|h| !h.is_empty()).map(String::as_str),
        Some(card),
    )?;
    if !sn.head.is_empty() {
        cx.follow_change(at.repo, &post, &sn.head)?;
        if let Some(c) = run_checks(cx.store, cx.hook, &sn.head)? {
            set_checks(cx.store, &post, Some(c))?;
        }
    }
    let state = sn.state.clone().unwrap_or_else(|| "open".into());
    if state != "open" {
        let who = if matches!(event, "pull.merged" | "pull.closed") {
            actor
        } else {
            sn.by.as_deref()
        };
        pull_state(cx, &post, &state, &sn.target, who)?;
    }
    save(
        cx.store,
        cx.hook,
        "pr",
        sn.number,
        &Item {
            post: post.clone(),
            version: sn.version,
            title: sn.title.clone(),
            state,
            draft,
            head: sn.head.clone(),
            base: sn.base.clone(),
            target: sn.target.clone(),
            review_at: String::new(),
        },
    )?;
    Ok(post)
}

/// The same for an issue.
fn observe_issue(
    cx: &mut Ctx,
    at: &Place,
    sn: &Snap,
    actor: Option<&str>,
    event: &str,
    fresh: bool,
) -> Result<Option<String>> {
    if sn.number <= 0 {
        return Ok(None);
    }
    let key = format!("{}#{}", at.repo, sn.number);
    let old = item(cx.store, cx.hook, "issue", sn.number)?;
    let (post, old) = match cx.link("issue", &key)? {
        Some(p) => (
            p,
            old.unwrap_or_else(|| Item {
                state: "open".into(),
                ..Default::default()
            }),
        ),
        None => {
            if sn.title.is_empty() {
                return Ok(None);
            }
            let author = sn
                .author
                .as_deref()
                .or(actor.filter(|_| event == "issue.created"));
            let author = name(cx.store, author)?;
            let url = page(at.web, at.repo, false, sn.number);
            let card = forge_card(
                "issue",
                &key,
                &url,
                vec![
                    ("Repository", at.repo.to_string()),
                    ("Author", author.clone()),
                ],
                true,
            );
            let post = cx.create(
                "issue",
                &key,
                PostType::Request,
                format!("{key}: {}", sn.title),
                format!(
                    "**{author}** opened [{key}]({url}) on GitCafe\n\n{}",
                    sn.body
                ),
                None,
                Some(card),
            )?;
            let new = Item {
                post: post.clone(),
                title: sn.title.clone(),
                state: "open".into(),
                ..Default::default()
            };
            (post, new)
        }
    };
    if let (Some(new), Some(had)) = (sn.version, old.version) {
        if new < had || (new == had && !fresh) {
            return Ok(Some(post));
        }
    }
    let mut it = Item {
        post: post.clone(),
        version: sn.version.or(old.version),
        ..old.clone()
    };
    if !sn.title.is_empty() && sn.title != old.title {
        it.title = sn.title.clone();
        cx.apply(Op::PostEdit {
            post: post.clone(),
            title: Some(clip(&format!("{key}: {}", sn.title), 290)),
            body: None,
            card: None,
        })?;
    }
    if let Some(st) = sn.state.as_deref().filter(|s| *s != old.state) {
        it.state = st.into();
        let who = match event {
            "issue.closed" | "issue.reopened" => actor,
            _ => sn.by.as_deref(),
        };
        let by = name(cx.store, who)?;
        if st == "open" {
            cx.note(&post, format!("Reopened by {by}"))?;
            cx.state(&post, PostState::Open)?;
            cx.card_state(&post, "Open", true)?;
        } else {
            cx.note(&post, format!("Closed by {by}"))?;
            cx.state(&post, PostState::Resolved)?;
            cx.card_state(&post, "Closed", false)?;
        }
    }
    save(cx.store, cx.hook, "issue", sn.number, &it)?;
    Ok(Some(post))
}

// MARK: Deliveries

struct Hook {
    space: String,
    secret: String,
    repo: String,
    web: String,
    repo_id: Option<String>,
    token: Option<String>,
}

fn hook_row(s: &Store, id: &str) -> Result<Hook> {
    let (space, forge, secret, url, repo_id, token): (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = s
        .conn()
        .query_row(
            "SELECT space, forge, secret, repo_url, repo_id, api_token FROM srv_hooks WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?
        .context("not found")?;
    ensure!(
        forge == FORGE,
        "forbidden: that connection isn't for GitCafe"
    );
    let (url, repo) = checked_repo(&url.unwrap_or_default())?;
    Ok(Hook {
        space,
        secret,
        web: url.trim_end_matches(&format!("/{repo}")).to_string(),
        repo,
        repo_id,
        token,
    })
}

impl Hook {
    /// Reads with the connection's own token; None without one.
    fn reader(&self, id: &str, pr: bool, number: i64) -> Option<Target> {
        Some(Target {
            hook: id.into(),
            space: self.space.clone(),
            pr,
            mr: false,
            forge: FORGE.into(),
            repo: self.repo.clone(),
            number,
            api: format!("{}/api", self.web),
            token: self.token.clone()?,
            personal: false,
            who: String::new(),
            repo_id: self.repo_id.clone(),
            lan: Default::default(),
        })
    }
}

/// `sha256=` and the hex HMAC-SHA256 of `<timestamp>.<body>`, compared in
/// constant time, with a timestamp near `now` (Unix seconds).
fn verify(
    secret: &str,
    timestamp: Option<&str>,
    signature: Option<&str>,
    body: &[u8],
    now: i64,
) -> Result<()> {
    ensure!(
        !secret.is_empty(),
        "forbidden: this connection has no secret yet"
    );
    let ts = timestamp
        .filter(|t| t.len() <= 15 && t.bytes().all(|b| b.is_ascii_digit()))
        .context("forbidden: unsigned webhook")?;
    let sig = signature
        .and_then(|s| s.strip_prefix("sha256="))
        .and_then(|s| hex::decode(s).ok())
        .context("forbidden: bad signature")?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(ts.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.verify_slice(&sig)
        .map_err(|_| anyhow::anyhow!("forbidden: signature does not match"))?;
    let at: i64 = ts.parse().context("forbidden: bad timestamp")?;
    ensure!(
        (now - at).abs() <= WINDOW_SECS,
        "forbidden: that delivery was signed too long ago"
    );
    Ok(())
}

/// Whether the delivery is about the connected repository. Answers the
/// repository's id to remember, the first time it is told with the name.
fn check_repo(h: &Hook, p: &Value) -> Result<Option<String>> {
    let other = || {
        anyhow::anyhow!(
            "forbidden: that delivery isn't about {}; if it was renamed, disconnect and connect it again",
            h.repo
        )
    };
    if p["type"] == "webhook.ping" {
        let o = &p["owner"];
        ensure!(
            o["kind"] == "repo",
            "forbidden: make the webhook in the repository's settings, not an organization's"
        );
        if let (Some(want), Some(got)) = (h.repo_id.as_deref(), o["repoId"].as_str()) {
            ensure!(want == got, other());
        }
        return Ok(None);
    }
    let r = &p["repository"];
    let id = r["id"]
        .as_str()
        .filter(|i| !i.is_empty())
        .ok_or_else(other)?;
    if let Some(want) = h.repo_id.as_deref() {
        ensure!(want == id, other());
    }
    match (r["owner"].as_str(), r["name"].as_str()) {
        (Some(o), Some(n)) => {
            ensure!(format!("{o}/{n}").eq_ignore_ascii_case(&h.repo), other());
            Ok(h.repo_id.is_none().then(|| id.to_string()))
        }
        // Names may be left out; then only a known id will do.
        _ => {
            ensure!(h.repo_id.is_some(), other());
            Ok(None)
        }
    }
}

fn is_seen(s: &Store, hook: &str, event: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_gitcafe_seen WHERE hook = ?1 AND event = ?2",
            [hook, event],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn see(s: &Store, hook: &str, event: &str) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_gitcafe_seen(hook, event, at) VALUES (?1, ?2, ?3)",
        params![hook, event, now_ms()],
    )?;
    Ok(())
}

/// What the API added to a delivery: the pull request or issue now, and the
/// comment or review.
#[derive(Default)]
struct Reads {
    item: Option<Value>,
    part: Option<Value>,
}

/// The pull request or issue a delivery is about.
fn subject(p: &Value) -> Option<(bool, i64)> {
    let n = |k: &str| p[k]["number"].as_i64().filter(|n| *n > 0);
    n("pull")
        .map(|n| (true, n))
        .or(n("issue").map(|n| (false, n)))
}

/// Reads what the delivery leaves out, when the connection has a token:
/// the item for a name that isn't known or an item not seen before, and a
/// comment's or review's author. Best effort, and quick.
async fn pre_read(t: &Target, p: &Value, want_item: bool, want_part: bool) -> Reads {
    let mut out = Reads::default();
    let part = match (p["type"].as_str().unwrap_or(""), t.pr) {
        ("pull.comment_created", _) => p["commentId"]
            .as_str()
            .map(|c| format!("{}/comments/{}", item_url(t), enc(c))),
        ("pull.review_submitted", _) => p["review"]["id"]
            .as_str()
            .map(|r| format!("{}/reviews/{}", item_url(t), enc(r))),
        _ => None,
    };
    let item = async {
        if want_item {
            read_item(t).await.ok()
        } else {
            None
        }
    };
    let part = async {
        match part {
            Some(u) if want_part => get(t, u).await.ok(),
            // Issues list their comments; the newest are last, so a long
            // thread's author may stay unnamed.
            None if want_part && p["type"] == "issue.comment_created" => {
                let l = get(t, format!("{}/comments/?limit=100", item_url(t)))
                    .await
                    .ok()?;
                let id = p["commentId"].as_str()?;
                l["items"]
                    .as_array()?
                    .iter()
                    .find(|c| c["id"] == id)
                    .cloned()
            }
            _ => None,
        }
    };
    if let Ok((i, c)) = tokio::time::timeout(PRE_READ, async { tokio::join!(item, part) }).await {
        out.item = i;
        out.part = c;
    }
    out
}

/// `POST /hooks/{id}` with GitCafe's headers.
pub(crate) async fn webhook(srv: Shared, id: String, h: HeaderMap, body: Bytes) -> ApiResult {
    if body.len() > MAX_BODY {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too large for a delivery".into(),
        ));
    }
    let hv = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let event = hv("x-gitcafe-event").unwrap_or_default();
    let (ts, sig) = (hv("x-gitcafe-timestamp"), hv("x-gitcafe-signature"));
    let (s2, i2) = (srv.clone(), id.clone());
    // Everything that can refuse it, before anything is read or changed.
    let (hook, p, pin) = blocking(move || {
        s2.with_store(|s| {
            let hook = hook_row(s, &i2)?;
            if hook.secret.is_empty() {
                return Ok((hook, Value::Null, None));
            }
            verify(
                &hook.secret,
                ts.as_deref(),
                sig.as_deref(),
                &body,
                now_ms() / 1000,
            )?;
            let p: Value = serde_json::from_slice(&body).context("invalid: the body isn't JSON")?;
            ensure!(
                p["type"] == event.as_str()
                    && p["id"]
                        .as_str()
                        .is_some_and(|i| !i.is_empty() && i.len() <= 200),
                "invalid: that delivery doesn't say which event it is"
            );
            let pin = check_repo(&hook, &p)?;
            Ok((hook, p, pin))
        })
    })
    .await?;
    if p.is_null() {
        // 425: GitCafe sends it again later, when the secret may be here.
        return Err(ApiError(
            StatusCode::TOO_EARLY,
            "refused: this connection has no secret yet; a space admin pastes it with forge_hook_secret".into(),
        ));
    }
    let event_id = text(&p["id"]);
    let (s2, i2, p2, e2) = (srv.clone(), id.clone(), p.clone(), event_id.clone());
    let (dup, want_item, want_part) = blocking(move || {
        s2.with_store(|s| {
            let Some((pr, n)) = subject(&p2) else {
                return Ok((is_seen(s, &i2, &e2)?, false, false));
            };
            let kind = if pr { "pr" } else { "issue" };
            let v = &p2[if pr { "pull" } else { "issue" }];
            let sn = snap(v);
            let actor = p2["actor"]["id"].as_str();
            let unnamed = |a: Option<&str>| -> Result<bool> {
                Ok(match a {
                    Some(a) => known(s, a)?.is_none(),
                    None => true,
                })
            };
            let new = item(s, &i2, kind, n)?.is_none();
            let want_item = sn.version.is_none()
                || sn.state.is_none()
                || (pr && sn.head.is_empty())
                || (new && unnamed(sn.author.as_deref().or(actor))?);
            let ty = p2["type"].as_str().unwrap_or("");
            let want_part = matches!(
                ty,
                "pull.comment_created" | "issue.comment_created" | "pull.review_submitted"
            ) && unnamed(actor)?;
            Ok((is_seen(s, &i2, &e2)?, want_item, want_part))
        })
    })
    .await?;
    if dup {
        return Ok(Json(json!({ "ok": true, "events": 0, "duplicate": true })));
    }
    let about = subject(&p);
    let reader = about.and_then(|(pr, n)| hook.reader(&id, pr, n));
    let reads = match &reader {
        Some(t) if want_item || want_part => pre_read(t, &p, want_item, want_part).await,
        _ => Reads::default(),
    };
    let (s2, i2) = (srv.clone(), id.clone());
    let n = blocking(move || {
        let bot = &s2.bot;
        s2.with_store(|s| {
            // The same delivery may have come twice at once.
            if is_seen(s, &i2, &event_id)? {
                return Ok(0);
            }
            if let Some(r) = &pin {
                s.conn().execute(
                    "UPDATE srv_hooks SET repo_id = ?2 WHERE id = ?1 AND repo_id IS NULL",
                    [&i2, r],
                )?;
            }
            let mut cx = Ctx {
                store: s,
                bot,
                hook: &i2,
                space: &hook.space,
                applied: vec![],
                woke: 0,
            };
            apply(&mut cx, &hook, &p, &reads)?;
            crate::forge_flow::refresh(&mut cx)?;
            let (n, woke) = (cx.applied.len(), cx.woke);
            if woke > 0 {
                s2.fire_due_reminders(s)?;
            }
            see(s, &i2, &event_id)?;
            s.conn().execute(
                "DELETE FROM srv_gitcafe_seen WHERE at < ?1",
                [now_ms() - SEEN_MS],
            )?;
            s.conn().execute(
                "DELETE FROM srv_gitcafe_runs WHERE at < ?1",
                [now_ms() - SEEN_MS],
            )?;
            s.conn().execute(
                "UPDATE srv_hooks SET last_delivery_at = ?2 WHERE id = ?1",
                params![i2, now_ms()],
            )?;
            Ok(n)
        })
    })
    .await?;
    srv.notify_pub();
    if let Some(t) = reader.filter(|t| t.pr) {
        // Checks from GitCafe's own CI send no delivery; look now.
        let s2 = srv.clone();
        tokio::spawn(async move {
            let _ = refresh_checks(&s2, &t).await;
            crate::forge_queue::kick(&s2, &t.hook);
        });
    }
    crate::forge_queue::kick(&srv, &id);
    Ok(Json(json!({ "ok": true, "events": n })))
}

/// One event, which may come late, twice (under another id) or before the
/// one it follows.
fn apply(cx: &mut Ctx, h: &Hook, p: &Value, reads: &Reads) -> Result<()> {
    let ty = p["type"].as_str().unwrap_or("").to_string();
    let actor = p["actor"]["id"].as_str().map(str::to_string);
    let at = Place {
        web: &h.web,
        repo: &h.repo,
    };
    for v in [&reads.item, &reads.part].into_iter().flatten() {
        learn(cx.store, &v["author"])?;
    }
    if ty == "ci.run_updated" {
        return run_updated(cx, &p["run"]);
    }
    let Some((pr, number)) = subject(p) else {
        return Ok(());
    };
    let observe = if pr { observe_pull } else { observe_issue };
    let shown = observe(
        cx,
        &at,
        &snap(&p[if pr { "pull" } else { "issue" }]),
        actor.as_deref(),
        &ty,
        false,
    )?;
    // Then what the API says now, if it was asked.
    let now = match &reads.item {
        Some(v) if v["number"].as_i64() == Some(number) => {
            observe(cx, &at, &snap(v), None, "", true)?
        }
        _ => None,
    };
    let Some(post) = now.or(shown) else {
        return Ok(());
    };
    match ty.as_str() {
        "issue.comment_created" | "pull.comment_created" => {
            let id = text(&p["commentId"]);
            let mark = format!("comment:{id}");
            if id.is_empty()
                || crate::forge_write::sent_by_us(cx.store, cx.hook, &id)?
                || is_seen(cx.store, cx.hook, &mark)?
            {
                return Ok(());
            }
            let c = if p["comment"].is_object() {
                &p["comment"]
            } else {
                reads.part.as_ref().unwrap_or(&Value::Null)
            };
            if c["hidden"] == true || c["deleted"] == true {
                return Ok(());
            }
            let who = c["authorActorId"].as_str().or(actor.as_deref());
            if pr {
                seen_by(cx.store, &post, "comment", who)?;
            }
            let by = name(cx.store, who)?;
            let link = page(h.web.as_str(), &h.repo, pr, number);
            let said = match c["body"].as_str() {
                Some(b) => format!("**{by}** on GitCafe{}:\n\n{b}{}", place(c), cut(c, &link)),
                None => format!("**{by}** commented on [GitCafe]({link})"),
            };
            cx.note(&post, clip(&said, 60_000))?;
            see(cx.store, cx.hook, &mark)?;
        }
        "pull.review_submitted" => reviewed(cx, h, p, number, &post, actor.as_deref())?,
        "pull.review_dismissed" => {
            let when = text(&p["createdAt"]);
            let it = item(cx.store, cx.hook, "pr", number)?.unwrap_or_default();
            if when >= it.review_at {
                set_review(cx.store, &post, None)?;
                review_at(cx.store, cx.hook, number, &when)?;
            }
            let by = name(cx.store, actor.as_deref())?;
            cx.note(&post, format!("{by} dismissed a review"))?;
        }
        _ => {}
    }
    Ok(())
}

/// " (`src/a.rs:12`)" for a comment on a line.
fn place(c: &Value) -> String {
    match (c["path"].as_str(), c["line"].as_i64()) {
        (Some(p), Some(l)) => format!(" (`{}:{l}`)", clip(&p.replace('`', "'"), 200)),
        (Some(p), None) => format!(" (`{}`)", clip(&p.replace('`', "'"), 200)),
        _ => String::new(),
    }
}

/// Says so when GitCafe shortened a text.
fn cut(v: &Value, link: &str) -> String {
    if v["bodyTruncated"] == true {
        format!("\n\n(the rest is on [GitCafe]({link}))")
    } else {
        String::new()
    }
}

fn review_at(s: &Store, hook: &str, number: i64, when: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_gitcafe_items SET review_at = ?3 WHERE hook = ?1 AND kind = 'pr' AND number = ?2",
        params![hook, number, when],
    )?;
    Ok(())
}

fn reviewed(
    cx: &mut Ctx,
    h: &Hook,
    p: &Value,
    number: i64,
    post: &str,
    actor: Option<&str>,
) -> Result<()> {
    let r = &p["review"];
    let who = r["authorActorId"].as_str().or(actor);
    let (state, verdict, kind) = match r["verdict"].as_str().unwrap_or("") {
        "approve" => ("approved", Some("approved"), "approve"),
        "request_changes" => (
            "requested changes",
            Some("changes_requested"),
            "request_changes",
        ),
        _ => ("reviewed", None, "review_comment"),
    };
    // A late delivery of an older verdict doesn't replace a newer one.
    let when = text(&p["createdAt"]);
    let it = item(cx.store, cx.hook, "pr", number)?.unwrap_or_default();
    if verdict.is_some() && when >= it.review_at {
        set_review(cx.store, post, verdict)?;
        review_at(cx.store, cx.hook, number, &when)?;
    }
    seen_by(cx.store, post, kind, who)?;
    let link = page(&h.web, &h.repo, true, number);
    let mut said = format!("{} {state}", name(cx.store, who)?);
    if let Some(sha) = r["commitOid"].as_str().filter(|c| *c != it.head) {
        said.push_str(&format!(" at `{}`", sha.get(..10).unwrap_or(sha)));
    }
    if let Some(b) = r["body"].as_str().filter(|b| !b.trim().is_empty()) {
        said.push_str(&format!(":\n\n{b}{}", cut(r, &link)));
    }
    for c in p["inlineComments"].as_array().into_iter().flatten() {
        let mark = format!("comment:{}", text(&c["id"]));
        if c["hidden"] == true || c["deleted"] == true || is_seen(cx.store, cx.hook, &mark)? {
            continue;
        }
        see(cx.store, cx.hook, &mark)?;
        if let Some(b) = c["body"].as_str() {
            said.push_str(&format!("\n\n•{}\n{b}{}", place(c), cut(c, &link)));
        }
    }
    cx.note(post, clip(&said, 60_000))
}

// MARK: Checks

/// What the Buildkite runs reported for a commit add up to.
fn run_checks(s: &Store, hook: &str, sha: &str) -> Result<Option<&'static str>> {
    let states: Vec<String> = s
        .conn()
        .prepare("SELECT state FROM srv_gitcafe_runs WHERE hook = ?1 AND sha = ?2")?
        .query_map([hook, sha], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(if states.is_empty() {
        None
    } else if states.iter().any(|s| s == "failed") {
        Some("failed")
    } else if states.iter().any(|s| s == "pending") {
        Some("pending")
    } else {
        Some("passed")
    })
}

fn run_updated(cx: &mut Ctx, r: &Value) -> Result<()> {
    let (id, sha) = (text(&r["id"]), text(&r["commitOid"]));
    let version = r["version"].as_i64().unwrap_or(0);
    if id.is_empty() || sha.is_empty() {
        return Ok(());
    }
    let state = match r["state"].as_str().unwrap_or("") {
        "passed" => "passed",
        "failed" | "canceled" | "errored" => "failed",
        _ => "pending",
    };
    // Only a newer version of the run says anything.
    let n = cx.store.conn().execute(
        "INSERT INTO srv_gitcafe_runs(hook, run, sha, version, state, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(hook, run) DO UPDATE SET sha = excluded.sha, version = excluded.version,
            state = excluded.state, at = excluded.at WHERE excluded.version > srv_gitcafe_runs.version",
        params![cx.hook, id, sha, version, state, now_ms()],
    )?;
    let Some(post) = cx.post_by_sha(&sha)?.filter(|_| n > 0) else {
        return Ok(());
    };
    let all = run_checks(cx.store, cx.hook, &sha)?;
    set_checks(cx.store, &post, all)?;
    if state == "pending" {
        return Ok(());
    }
    let what = clip(&text(&r["context"]), 200);
    let said = r["state"].as_str().unwrap_or(state);
    let note = match r["externalUrl"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
    {
        Some(u) => format!("Check [{what}]({u}): {said}"),
        None => format!("Check {what}: {said}"),
    };
    cx.note(&post, note)?;
    match all {
        Some("passed") => cx.built(&post, &sha, "", true, &what),
        Some("failed") if state == "failed" => cx.built(&post, &sha, "", false, &what),
        _ => Ok(()),
    }
}

/// Every check on a pull request's head: passed, failed, pending or none.
fn checks_of(v: &Value) -> &'static str {
    let c = &v["checks"];
    let n = |k: &str| c[k].as_i64().unwrap_or(0);
    if n("failing") > 0 {
        "failed"
    } else if n("pending") > 0 {
        "pending"
    } else if n("total") == 0 {
        "none"
    } else {
        "passed"
    }
}

/// The checks now, for the merge queue.
pub(crate) async fn live_checks(t: &Target) -> Result<String, ApiError> {
    Ok(checks_of(&get(t, format!("{}/status", item_url(t))).await?).into())
}

/// Reads a pull request's checks and whether it can be merged.
async fn refresh_checks(srv: &Shared, t: &Target) -> Result<(), ApiError> {
    let v = get(t, format!("{}/status", item_url(t))).await?;
    let (s2, hook, number) = (srv.clone(), t.hook.clone(), t.number);
    blocking(move || {
        let mut changed = false;
        s2.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_gitcafe_items SET checked_at = ?3 WHERE hook = ?1 AND kind = 'pr' AND number = ?2",
                params![hook, number, now_ms()],
            )?;
            changed = item(s, &hook, "pr", number)?
                .is_some_and(|i| v["headOid"] == i.head.as_str() && i.state == "open");
            Ok(())
        })?;
        if !changed {
            return Ok(());
        }
        with_ctx(&s2, &hook, |cx| {
            let Some(it) = item(cx.store, cx.hook, "pr", number)? else {
                return Ok(());
            };
            let can = match v["merge"]["verdict"]["kind"].as_str() {
                Some("mergeable") => Some(true),
                Some("blocked") => Some(false),
                _ => None,
            };
            set_mergeable(cx.store, &it.post, can)?;
            let had: Option<String> = cx
                .store
                .conn()
                .query_row(
                    "SELECT checks FROM srv_forge_pr_status WHERE post = ?1",
                    [&it.post],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let now = Some(checks_of(&v)).filter(|c| *c != "none");
            if now == had.as_deref() {
                return Ok(());
            }
            set_checks(cx.store, &it.post, now)?;
            let sha = it.head.get(..10).unwrap_or(&it.head).to_string();
            if let Some(c) = now.filter(|c| *c != "pending") {
                cx.note(&it.post, format!("Checks {c} on `{sha}`"))?;
                cx.built(&it.post, &it.head, "", c == "passed", "all checks")?;
            }
            let woke = cx.woke;
            crate::forge_flow::refresh(cx)?;
            if woke > 0 {
                s2.fire_due_reminders(cx.store)?;
            }
            Ok(())
        })
    })
    .await
}

// MARK: The secret

/// Not `Debug`: it holds the secret.
#[derive(Deserialize)]
struct SecretB {
    secret: String,
}

/// Gives a connection the signing secret GitCafe showed (or a new one).
/// Space admins, in person. The secret is never answered, and the audit log
/// says only that it was set.
async fn put_secret(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SecretB>,
) -> ApiResult {
    let a = crate::onboarding::in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let (space, forge, had): (String, String, String) = s
                    .conn()
                    .query_row(
                        "SELECT space, forge, secret FROM srv_hooks WHERE id = ?1",
                        [&id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                    .context("not found")?;
                let role = s.role(&space, &a.account)?.context("not found")?;
                ensure!(
                    role == "owner" || role == "admin",
                    "forbidden: only space admins can set a connection's secret"
                );
                ensure!(
                    forge == FORGE,
                    "invalid: only a GitCafe connection takes a secret; the others make their own"
                );
                let secret = b.secret.trim();
                ensure!(
                    (20..=256).contains(&secret.len())
                        && secret.bytes().all(|b| b.is_ascii_graphic()),
                    "invalid: paste the whole signing secret GitCafe showed (20 to 256 characters)"
                );
                s.conn().execute(
                    "UPDATE srv_hooks SET secret = ?2 WHERE id = ?1",
                    [&id, secret],
                )?;
                let replaced = !had.is_empty();
                db::audit(
                    s,
                    &a.account,
                    if replaced {
                        "hook_secret_replaced"
                    } else {
                        "hook_secret_set"
                    },
                    &id,
                )?;
                Ok(json!({ "ok": true, "hook": id, "secret_set": true, "replaced": replaced }))
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/hooks/{id}/secret", put(put_secret))
}

/// Forgets what was kept for a connection that was removed.
pub(crate) fn forget(s: &Store, hook: &str) -> Result<()> {
    for t in ["seen", "items", "runs", "merges"] {
        s.conn().execute(
            &format!("DELETE FROM srv_gitcafe_{t} WHERE hook = ?1"),
            [hook],
        )?;
    }
    Ok(())
}

// MARK: Reviews

fn same_head(want: &str, head: &str) -> bool {
    !want.is_empty() && (want == head || (want.len() >= 10 && head.starts_with(want)))
}

/// Reads the pull request, brings its post up to date, and answers what the
/// post showed before and what it looks like now.
async fn look(srv: &Shared, t: &Target) -> Result<(Item, Snap, Value), ApiError> {
    let v = read_item(t).await?;
    let sn = snap(&v);
    let (s2, hook, repo, web, v2, s3, n) = (
        srv.clone(),
        t.hook.clone(),
        t.repo.clone(),
        web_of(&t.api).to_string(),
        v.clone(),
        sn.clone(),
        t.number,
    );
    let had = blocking(move || {
        with_ctx(&s2, &hook, |cx| {
            let had = item(cx.store, cx.hook, "pr", n)?.unwrap_or_default();
            learn(cx.store, &v2["author"])?;
            let at = Place {
                web: &web,
                repo: &repo,
            };
            observe_pull(cx, &at, &s3, None, "", true)?;
            Ok(had)
        })
    })
    .await?;
    Ok((had, sn, v))
}

/// Brings the post up to date after the server changed the pull request.
pub(crate) async fn reread(srv: &Shared, t: &Target) -> Result<(), ApiError> {
    look(srv, t).await.map(|_| ())
}

/// Refuses when the pull request isn't at the commits the person saw.
fn unmoved(name: &str, b: &ActionB, had: &Item, now: &Snap) -> Result<(), ApiError> {
    if now.head.is_empty() {
        return Err(invalid(format!(
            "invalid: GitCafe hasn't worked out {name}'s commits yet; try again in a moment"
        )));
    }
    let want = b.head.as_deref().unwrap_or(&had.head);
    if !same_head(want, &now.head) {
        return Err(invalid(format!(
            "invalid: {name} moved: new commits were pushed since you looked (head is now `{}`); look at them first",
            now.head.get(..10).unwrap_or(&now.head)
        )));
    }
    if b.base.as_deref().is_some_and(|x| !same_head(x, &now.base))
        || (!had.target.is_empty() && had.target != now.target)
    {
        return Err(invalid(format!(
            "invalid: {name} moved: its base is now `{}` at `{}`; look at it again first",
            now.target,
            now.base.get(..10).unwrap_or(&now.base)
        )));
    }
    Ok(())
}

/// Posts a review of the commit the person saw.
pub(crate) async fn review(
    srv: &Shared,
    t: &Target,
    b: &ActionB,
    event: &str,
    body: &str,
) -> Result<Value, ApiError> {
    let (had, now, v) = look(srv, t).await?;
    let name = t.name();
    crate::forge_prs::check_open(&name, &info(&v), false)?;
    if event != "comment" {
        unmoved(&name, b, &had, &now)?;
    }
    let mut rb = json!({
        "verdict": event,
        "commitOid": now.head,
        "expectedVersion": now.version,
        "requestId": new_id("rv"),
    });
    if !body.is_empty() {
        rb["body"] = json!(body);
    }
    let c = Call {
        method: "POST",
        url: format!("{}/reviews", item_url(t)),
        body: rb,
    };
    // The same request id makes a second try safe when the answer was lost.
    let mut out = match call(t, &c).await {
        Err(r) if r.status == 0 || r.status >= 500 => call(t, &c).await?,
        r => r?,
    };
    if out.is_object() {
        out["html_url"] = json!(page(web_of(&t.api), &t.repo, true, t.number));
    }
    Ok(out)
}

// MARK: Merging

/// A merge asked for. `sent`: how it went isn't known. `accepted`: GitCafe
/// is doing it. Then merged, failed or lost.
#[derive(Debug, Clone)]
struct Row {
    id: String,
    hook: String,
    post: String,
    number: i64,
    account: String,
    strategy: String,
    version: i64,
    head: String,
    base: String,
    target: String,
    operation: Option<String>,
    state: String,
    created_at: i64,
    updated_at: i64,
}

fn rows(s: &Store, cond: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Row>> {
    Ok(s.conn()
        .prepare(&format!(
            "SELECT id, hook, post, number, account, strategy, version, head, base, target, operation, state, created_at, updated_at
             FROM srv_gitcafe_merges WHERE state IN ('sent', 'accepted') AND {cond} ORDER BY created_at"
        ))?
        .query_map(args, |r| {
            Ok(Row {
                id: r.get(0)?,
                hook: r.get(1)?,
                post: r.get(2)?,
                number: r.get(3)?,
                account: r.get(4)?,
                strategy: r.get(5)?,
                version: r.get(6)?,
                head: r.get(7)?,
                base: r.get(8)?,
                target: r.get(9)?,
                operation: r.get(10)?,
                state: r.get(11)?,
                created_at: r.get(12)?,
                updated_at: r.get(13)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Whether a merge of the post's pull request hasn't settled.
pub(crate) fn unsettled(s: &Store, post: &str) -> Result<bool> {
    Ok(!rows(s, "post = ?1", &[&post])?.is_empty())
}

/// What `pull_requests` adds to a GitCafe row: the commits to send back with
/// a merge or review, and whether one is being merged.
pub(crate) fn list_extra(s: &Store, post: &str) -> Result<Value> {
    let got: Option<(String, String, bool)> = s
        .conn()
        .query_row(
            "SELECT head, base, draft FROM srv_gitcafe_items WHERE post = ?1 AND kind = 'pr'",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (head, base, draft) = got.unwrap_or_default();
    Ok(json!({"head": head, "base": base, "draft": draft, "merging": unsettled(s, post)?}))
}

fn busy() -> &'static Mutex<HashSet<String>> {
    static B: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashSet::new()))
}

/// One merge call at a time for a pull request.
struct Busy(String);

impl Busy {
    fn take(hook: &str, number: i64) -> Option<Busy> {
        let k = format!("{hook}#{number}");
        let mut b = busy()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only a claim that was made may build a `Busy`: dropping one gives
        // the claim back, and takes this lock to do so.
        if b.insert(k.clone()) {
            Some(Busy(k))
        } else {
            None
        }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        busy()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// How a merge stands.
#[derive(Debug, Clone, PartialEq)]
enum Stand {
    Merged(Option<String>),
    Failed(String),
    /// GitCafe is doing it; its operation id.
    Running(Option<String>),
}

fn stand_of(v: &Value) -> Stand {
    let s = |k: &str| v[k].as_str();
    match s("state") {
        Some("completed") if s("resultOid").is_some() => {
            Stand::Merged(s("resultOid").map(str::to_string))
        }
        // GitCafe itself isn't sure yet: the pull request will say.
        Some("failed") if s("reason") != Some("reconciliation-required") => {
            let why = s("failure").or(s("reason")).unwrap_or("rejected");
            Stand::Failed(match why {
                "conflict" | "native-conflict" => "it has conflicts with its base".into(),
                "precondition-changed" | "merge-precondition-changed" => {
                    "it changed while it was being merged; look at it again".into()
                }
                "too-large" => "the merge is too large for GitCafe".into(),
                "lfs-unsupported" => "GitCafe can't merge these Git LFS files".into(),
                "already-up-to-date" => "its base already has these commits".into(),
                other => format!("GitCafe says: {}", clip(&other.replace('-', " "), 100)),
            })
        }
        _ => Stand::Running(s("id").map(str::to_string)),
    }
}

/// GitCafe's name for a method.
pub(crate) fn strategy(method: &str) -> Result<&'static str> {
    Ok(match method {
        "merge" => "merge",
        "squash" => "squash",
        "rebase" => "rebase",
        "fast_forward" | "fast-forward" => "fast-forward",
        other => {
            anyhow::bail!("invalid: method is merge, squash, rebase or fast_forward, not {other}")
        }
    })
}

/// Why a merge that asks for the branch to go is refused.
pub(crate) const NO_DELETE: &str = "invalid: GitCafe deletes merged branches by the repository's own setting (Automatically delete head branches), not with a merge; merge without delete_branch";

/// `forge_action do: "merge"`.
pub(crate) async fn merge(
    srv: &Shared,
    account: &str,
    post: &str,
    b: &ActionB,
    t: Target,
) -> Result<Value, ApiError> {
    let how = strategy(b.method.as_deref().unwrap_or("merge"))?;
    if b.delete_branch == Some(true) {
        return Err(invalid(NO_DELETE));
    }
    let name = t.name();
    // The background look at a merge takes a moment too.
    let mut held = Busy::take(&t.hook, t.number);
    for _ in 0..20 {
        if held.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        held = Busy::take(&t.hook, t.number);
    }
    let Some(_busy) = held else {
        return Err(invalid(format!(
            "invalid: {name} is being merged right now"
        )));
    };
    let (s2, hook, n) = (srv.clone(), t.hook.clone(), t.number);
    let open =
        blocking(move || s2.with_store(|s| rows(s, "hook = ?1 AND number = ?2", &[&hook, &n])))
            .await?
            .pop();
    if let Some(row) = open {
        // Asked for before: say how it stands, never merge twice.
        let st = stand(&t, &row).await;
        match st {
            Some(Stand::Running(_)) if row.state == "accepted" => {
                return follow(srv, &t, &row).await
            }
            Some(Stand::Merged(_)) => return report(srv, &t, &row, st.unwrap()).await,
            Some(Stand::Failed(_)) => return report(srv, &t, &row, st.unwrap()).await,
            None if row.state == "accepted" => return follow(srv, &t, &row).await,
            _ if row.account == account && row.strategy == how => {
                return submit(srv, &t, row).await
            }
            _ if now_ms() - row.created_at < 600_000 => {
                return Err(invalid(format!(
                    "invalid: a merge of {name} was asked for a moment ago and GitCafe hasn't said how it went; try again in a few minutes"
                )))
            }
            _ => {
                settle(
                    srv,
                    &row,
                    Err("GitCafe never said how it went".into()),
                    false,
                )
                .await?;
            }
        }
    }
    let (had, now, v) = look(srv, &t).await?;
    crate::forge_prs::check_open(&name, &info(&v), true)?;
    unmoved(&name, b, &had, &now)?;
    let version = now.version.ok_or_else(|| {
        invalid(format!(
            "invalid: GitCafe didn't say which version of {name} this is"
        ))
    })?;
    if now.base.is_empty() {
        return Err(invalid(format!(
            "invalid: GitCafe hasn't worked out {name}'s base yet; try again in a moment"
        )));
    }
    let row = Row {
        id: new_id("gm"),
        hook: t.hook.clone(),
        post: post.into(),
        number: t.number,
        account: account.into(),
        strategy: how.into(),
        version,
        head: now.head,
        base: now.base,
        target: now.target,
        operation: None,
        state: "sent".into(),
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    // Written down first: if the answer is lost, the same request is sent.
    let (s2, r) = (srv.clone(), row.clone());
    blocking(move || {
        s2.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_gitcafe_merges(id, hook, post, number, account, strategy, version, head, base, target, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'sent', ?11, ?11)",
                params![r.id, r.hook, r.post, r.number, r.account, r.strategy, r.version, r.head, r.base, r.target, r.created_at],
            )?;
            Ok(())
        })
    })
    .await?;
    submit(srv, &t, row).await
}

/// The merge call: the same for the same row, however often it is sent.
fn merge_call(t: &Target, r: &Row) -> Call {
    Call {
        method: "POST",
        url: format!("{}/merge", item_url(t)),
        body: json!({
            "requestId": r.id,
            "expectedVersion": r.version,
            "headOid": r.head,
            "baseOid": r.base,
            "strategy": r.strategy,
        }),
    }
}

async fn submit(srv: &Shared, t: &Target, row: Row) -> Result<Value, ApiError> {
    match call(t, &merge_call(t, &row)).await {
        Ok(v) => match stand_of(&v) {
            Stand::Running(op) => {
                let mut row = row;
                row.state = "accepted".into();
                row.operation = op;
                let (s2, r) = (srv.clone(), row.clone());
                blocking(move || {
                    s2.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_gitcafe_merges SET state = 'accepted', operation = ?2, updated_at = ?3 WHERE id = ?1",
                            params![r.id, r.operation, now_ms()],
                        )?;
                        Ok(())
                    })
                })
                .await?;
                follow(srv, t, &row).await
            }
            st => report(srv, t, &row, st).await,
        },
        Err(r) if r.unsure() => {
            let limited = r.status == 429;
            let e = ApiError::from(r);
            Err(ApiError(
                e.0,
                format!(
                    "{}. {}",
                    e.1,
                    if limited {
                        "Merge again after that; the same request is sent"
                    } else {
                        "Whether it was merged isn't known yet; merging again sends the same request, so it can't merge twice"
                    }
                ),
            ))
        }
        Err(r) => {
            let e = ApiError::from(r);
            settle(srv, &row, Err(e.1.clone()), false).await?;
            Err(e)
        }
    }
}

/// How a merge stands, from its operation and then the pull request. None:
/// nobody says.
async fn stand(t: &Target, row: &Row) -> Option<Stand> {
    if let Some(op) = &row.operation {
        match get(t, format!("{}/merge/{}", item_url(t), enc(op))).await {
            Ok(v) => match stand_of(&v) {
                Stand::Running(_) if v["state"] == "accepted" => {
                    return Some(Stand::Running(Some(op.clone())))
                }
                // Completed without a commit, or not sure: ask the pull request.
                Stand::Running(_) => {}
                st => return Some(st),
            },
            Err(r) if r.status == 429 => return None,
            Err(_) => {}
        }
    }
    let v = read_item(t).await.ok()?;
    if v["state"] == "merged" {
        return Some(Stand::Merged(
            v["mergeResultOid"].as_str().map(str::to_string),
        ));
    }
    if v["state"] == "closed" {
        return Some(Stand::Failed("it was closed".into()));
    }
    Some(Stand::Running(row.operation.clone()))
}

/// Waits a little for an accepted merge, then says it is still merging.
async fn follow(srv: &Shared, t: &Target, row: &Row) -> Result<Value, ApiError> {
    let until = std::time::Instant::now() + Duration::from_secs(4);
    let mut first = true;
    while first || std::time::Instant::now() < until {
        if !first {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        first = false;
        match stand(t, row).await {
            Some(Stand::Running(_)) => {}
            None => break,
            Some(st) => return report(srv, t, row, st).await,
        }
    }
    let (s2, r) = (srv.clone(), row.clone());
    blocking(move || {
        with_ctx(&s2, &r.hook, |cx| {
            if cx.card_label(&r.post)?.as_deref() == Some("Open") {
                let who = cx
                    .store
                    .person(&r.account)
                    .map(|p| p.name)
                    .unwrap_or_default();
                cx.note(
                    &r.post,
                    format!(
                        "{who} asked GitCafe to merge it into `{}` ({}); GitCafe is still merging",
                        r.target, r.strategy
                    ),
                )?;
                cx.card_state(&r.post, "Merging", true)?;
            }
            Ok(())
        })
    })
    .await?;
    let mut out = answer(t, row);
    out["merged"] = json!(false);
    out["merging"] = json!(true);
    out["operation"] = json!(row.operation);
    out["message"] =
        json!("GitCafe has the merge and is still doing it; the thread says when it's done");
    Ok(out)
}

fn answer(t: &Target, row: &Row) -> Value {
    json!({
        "ok": true,
        "target": t.name(),
        "action": "merge",
        "method": row.strategy,
        "branch_deleted": null,
        "branch_error": null,
        "as": if t.personal { "you" } else { "the connection" },
        "url": page(web_of(&t.api), &t.repo, true, t.number),
    })
}

/// Settles a merge that ended while the person waits, and answers it.
async fn report(srv: &Shared, t: &Target, row: &Row, st: Stand) -> Result<Value, ApiError> {
    match st {
        Stand::Merged(sha) => {
            settle(srv, row, Ok(()), false).await?;
            let mut out = answer(t, row);
            out["merged"] = json!(true);
            out["merging"] = json!(false);
            out["sha"] = json!(sha);
            Ok(out)
        }
        Stand::Failed(why) => {
            settle(srv, row, Err(why.clone()), false).await?;
            Err(invalid(format!(
                "invalid: GitCafe didn't merge {}: {why}",
                t.name()
            )))
        }
        Stand::Running(_) => Err(invalid(format!(
            "invalid: GitCafe is still merging {}",
            t.name()
        ))),
    }
}

/// Writes down how a merge ended, once, and shows it in the thread.
/// `later`: nobody is waiting for the answer, so the thread says a refusal
/// too.
async fn settle(
    srv: &Shared,
    row: &Row,
    end: Result<(), String>,
    later: bool,
) -> Result<(), ApiError> {
    let (s2, r, e) = (srv.clone(), row.clone(), end);
    blocking(move || {
        with_ctx(&s2, &r.hook, |cx| {
            let n = cx.store.conn().execute(
                "UPDATE srv_gitcafe_merges SET state = ?2, reason = ?3, updated_at = ?4
                 WHERE id = ?1 AND state IN ('sent', 'accepted')",
                params![
                    r.id,
                    if e.is_ok() { "merged" } else { "failed" },
                    e.as_ref().err(),
                    now_ms()
                ],
            )?;
            if n == 0 {
                return Ok(());
            }
            let who = cx
                .store
                .person(&r.account)
                .map(|p| p.name)
                .unwrap_or_default();
            let label = cx.card_label(&r.post)?.unwrap_or_default();
            match &e {
                Ok(()) => {
                    if label != "Merged" {
                        cx.note(
                            &r.post,
                            format!(
                                "{who} merged it into `{}` from Blastfurnace ({})",
                                r.target, r.strategy
                            ),
                        )?;
                        cx.state(&r.post, PostState::Resolved)?;
                        cx.card_state(&r.post, "Merged", false)?;
                    }
                    cx.store.conn().execute(
                        "UPDATE srv_gitcafe_items SET state = 'merged' WHERE hook = ?1 AND kind = 'pr' AND number = ?2",
                        params![r.hook, r.number],
                    )?;
                }
                Err(why) => {
                    if later || label == "Merging" {
                        cx.note(
                            &r.post,
                            format!("The merge {who} asked for didn't go through: {why}"),
                        )?;
                    }
                    if label == "Merging" {
                        cx.card_state(&r.post, "Open", true)?;
                    }
                }
            }
            crate::forge_flow::refresh(cx)?;
            db::audit(
                cx.store,
                &r.account,
                "forge_write",
                &format!(
                    "merge ({}) on #{} from {}: {}",
                    r.strategy,
                    r.number,
                    r.post,
                    if e.is_ok() { "merged" } else { "not merged" }
                ),
            )
        })
    })
    .await
}

/// How the last merge asked for on a post ended; None while it hasn't.
pub(crate) fn ended(s: &Store, post: &str) -> Result<Option<Result<(), String>>> {
    Ok(s.conn()
        .query_row(
            "SELECT state, coalesce(reason, '') FROM srv_gitcafe_merges WHERE post = ?1 ORDER BY created_at DESC LIMIT 1",
            [post],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .and_then(|(st, why)| match st.as_str() {
            "merged" => Some(Ok(())),
            "failed" => Some(Err(why)),
            _ => None,
        }))
}

// MARK: In the background

/// A target for reading how `row` ended: whoever asked for it, or else the
/// connection's own token.
fn reader_for(s: &Store, row: &Row) -> Option<Target> {
    target(s, &row.account, &row.post).ok().or_else(|| {
        hook_row(s, &row.hook)
            .ok()?
            .reader(&row.hook, true, row.number)
    })
}

/// Looks once at each merge that hasn't settled; only ever reads.
async fn sweep_merges(srv: &Shared) -> Result<()> {
    for row in srv.with_store(|s| rows(s, "1 = 1", &[]))? {
        let age = now_ms() - row.created_at;
        if now_ms() - row.updated_at < (age / 4).min(60_000) {
            continue;
        }
        let Some(_busy) = Busy::take(&row.hook, row.number) else {
            continue;
        };
        let t = srv.with_store(|s| Ok(reader_for(s, &row)))?;
        let st = match &t {
            Some(t) => stand(t, &row).await,
            None => None,
        };
        let shown = srv.with_store(|s| {
            Ok(item(s, &row.hook, "pr", row.number)?.is_some_and(|i| i.state == "merged"))
        })?;
        let end = match st {
            Some(Stand::Merged(_)) => Ok(()),
            // A delivery said so.
            _ if shown => Ok(()),
            Some(Stand::Failed(why)) => Err(why),
            _ if age > LOST_MS => Err(
                "GitCafe didn't say how it went in a day; look there before merging again".into(),
            ),
            _ => {
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_gitcafe_merges SET updated_at = ?2 WHERE id = ?1",
                        params![row.id, now_ms()],
                    )?;
                    Ok(())
                })?;
                continue;
            }
        };
        settle(srv, &row, end, true)
            .await
            .map_err(|e| anyhow::anyhow!(e.1))?;
    }
    Ok(())
}

/// Looks at the checks of open pull requests that moved in the last day and
/// whose checks haven't finished.
async fn sweep_checks(srv: &Shared, wait: &mut HashMap<String, i64>) -> Result<()> {
    let every = if cfg!(debug_assertions) {
        2_000
    } else {
        120_000
    };
    let now = now_ms();
    let due: Vec<(String, i64)> = srv.with_store(|s| {
        Ok(s.conn()
            .prepare(
                "SELECT i.hook, i.number FROM srv_gitcafe_items i
                 JOIN srv_hooks h ON h.id = i.hook AND h.api_token IS NOT NULL
                 LEFT JOIN srv_forge_pr_status st ON st.post = i.post
                 WHERE i.kind = 'pr' AND i.state = 'open' AND coalesce(st.checks, 'pending') = 'pending'
                   AND i.at > ?1 AND i.checked_at < ?2 - max(?3, (?2 - i.at) / 10)
                 ORDER BY i.checked_at LIMIT 20",
            )?
            .query_map(params![now - 86_400_000, now, every], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    for (hook, n) in due {
        if wait.get(&hook).is_some_and(|w| *w > now_ms()) {
            continue;
        }
        let Some(t) = srv.with_store(|s| Ok(hook_row(s, &hook)?.reader(&hook, true, n)))? else {
            continue;
        };
        if refresh_checks(srv, &t).await.is_err() {
            // Refused or told to wait: leave this connection alone a while.
            wait.insert(hook, now_ms() + every * 5);
        } else {
            crate::forge_queue::kick(srv, &hook);
        }
    }
    Ok(())
}

pub fn spawn(srv: Shared) {
    let every = if cfg!(debug_assertions) { 1 } else { 10 };
    tokio::spawn(async move {
        let mut wait = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(every)).await;
            if let Err(e) = sweep_merges(&srv).await {
                crate::report!("gitcafe merges: {e:#}");
            }
            if let Err(e) = crate::forge_queue::settle_gitcafe(&srv).await {
                crate::report!("gitcafe merge queue: {e:#}");
            }
            if let Err(e) = sweep_checks(&srv, &mut wait).await {
                crate::report!("gitcafe checks: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &str, ts: &str, body: &str) -> String {
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(format!("{ts}.{body}").as_bytes());
        format!("sha256={}", hex::encode(m.finalize().into_bytes()))
    }

    #[test]
    fn one_at_a_time_merges() {
        let first = Busy::take("hk_busy", 1);
        assert!(first.is_some());
        assert!(Busy::take("hk_busy", 1).is_none());
        // Being refused doesn't give the first one's claim back.
        assert!(Busy::take("hk_busy", 1).is_none());
        assert!(Busy::take("hk_busy", 2).is_some());
        drop(first);
        assert!(Busy::take("hk_busy", 1).is_some());
    }

    #[test]
    fn signatures_cover_the_timestamp() {
        let (secret, body, now) = ("not-a-real-secret-only-a-test", r#"{"id":"e1"}"#, 1_000_000);
        let ok = |ts: &str, sig: &str, b: &str, s: &str| {
            verify(s, Some(ts), Some(sig), b.as_bytes(), now).is_ok()
        };
        let sig = sign(secret, "1000000", body);
        assert!(ok("1000000", &sig, body, secret));
        // Another secret, body or timestamp.
        assert!(!ok("1000000", &sig, body, "another-secret-for-the-test"));
        assert!(!ok("1000000", &sig, r#"{"id":"e2"}"#, secret));
        assert!(!ok("1000001", &sig, body, secret));
        // The body alone isn't what is signed.
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(body.as_bytes());
        let alone = format!("sha256={}", hex::encode(m.finalize().into_bytes()));
        assert!(!ok("1000000", &alone, body, secret));
        // Too old, too new, or not a number.
        for ts in ["999699", "1000301"] {
            assert!(!ok(ts, &sign(secret, ts, body), body, secret), "{ts}");
        }
        assert!(ok("999701", &sign(secret, "999701", body), body, secret));
        assert!(!ok(
            "+1000000",
            &sign(secret, "+1000000", body),
            body,
            secret
        ));
        // No secret accepts nothing, even a signature made with none.
        assert!(!ok("1000000", &sign("", "1000000", body), body, ""));
        assert!(verify(secret, None, Some(&sig), body.as_bytes(), now).is_err());
        assert!(verify(secret, Some("1000000"), None, body.as_bytes(), now).is_err());
    }

    #[test]
    fn only_gitcafe_addresses() {
        assert_eq!(
            checked_repo("https://git.cafe/acme/app.git/").unwrap(),
            ("https://git.cafe/acme/app".into(), "acme/app".into())
        );
        for bad in [
            "",
            "https://git.cafe",
            "https://git.cafe/acme",
            "https://git.cafe/acme/app/pull/1",
            "http://git.cafe/acme/app",
            "https://git.cafe:8443/acme/app",
            "https://git.cafe.example/acme/app",
            "https://user:pw@git.cafe/acme/app",
            "https://git.cafe/acme/app?x=1",
            "https://github.com/acme/app",
            "https://git.cafe/acme/..%2f",
        ] {
            assert!(checked_repo(bad).is_err(), "{bad}");
        }
    }

    fn hook(id: Option<&str>) -> Hook {
        Hook {
            space: "s".into(),
            secret: "x".into(),
            repo: "acme/app".into(),
            web: HOME.into(),
            repo_id: id.map(str::to_string),
            token: None,
        }
    }

    #[test]
    fn deliveries_are_for_one_repository() {
        let p = |id: &str, name: &str| json!({"type": "pull.created", "repository": {"id": id, "orgId": "o", "owner": "Acme", "name": name}});
        assert_eq!(
            check_repo(&hook(None), &p("r1", "app")).unwrap().as_deref(),
            Some("r1")
        );
        assert!(check_repo(&hook(None), &p("r1", "other")).is_err());
        assert_eq!(
            check_repo(&hook(Some("r1")), &p("r1", "app")).unwrap(),
            None
        );
        // The name went to another repository.
        assert!(check_repo(&hook(Some("r1")), &p("r2", "app")).is_err());
        let bare = json!({"type": "pull.created", "repository": {"id": "r1", "orgId": "o"}});
        assert!(check_repo(&hook(None), &bare).is_err());
        assert!(check_repo(&hook(Some("r1")), &bare).is_ok());
        assert!(check_repo(&hook(None), &json!({"type": "pull.created"})).is_err());
        let ping = |o: Value| json!({"type": "webhook.ping", "owner": o});
        assert!(check_repo(&hook(None), &ping(json!({"kind": "repo", "repoId": "r1"}))).is_ok());
        assert!(check_repo(
            &hook(Some("r1")),
            &ping(json!({"kind": "repo", "repoId": "r2"}))
        )
        .is_err());
        assert!(check_repo(&hook(None), &ping(json!({"kind": "org", "orgId": "o"}))).is_err());
    }

    #[test]
    fn reads_deliveries_and_the_api_alike() {
        let a = snap(
            &json!({"number": 7, "title": "T", "state": "open", "version": 3, "authorActorId": "u1", "headOid": "abc"}),
        );
        let b = snap(
            &json!({"number": 7, "title": "T", "state": "open", "version": 3, "author": {"kind": "local", "actorId": "u1", "handle": "aiko"}, "headOid": "abc"}),
        );
        assert_eq!(a, b);
        for (st, want) in [
            ("triage", "open"),
            ("started", "open"),
            ("completed", "closed"),
            ("canceled", "closed"),
        ] {
            let k = if st == "started" {
                "stateType"
            } else {
                "state"
            };
            assert_eq!(snap(&json!({k: st})).state.as_deref(), Some(want));
        }
        assert_eq!(snap(&json!({})).state, None);
        assert_eq!(
            info(&json!({"state": "open", "draft": true})).mergeable,
            Some(false)
        );
    }

    #[test]
    fn a_merge_is_only_merged_when_gitcafe_says_so() {
        let run = |v: Value| stand_of(&v);
        assert_eq!(
            run(json!({"id": "m1", "state": "completed", "resultOid": "abc"})),
            Stand::Merged(Some("abc".into()))
        );
        for v in [
            json!({"id": "m1", "state": "accepted"}),
            json!({"id": "m1", "state": "completed"}),
            json!({"id": "m1", "state": "failed", "reason": "reconciliation-required"}),
            json!({"id": "m1", "state": "something new"}),
        ] {
            assert_eq!(run(v), Stand::Running(Some("m1".into())));
        }
        assert_eq!(run(Value::Null), Stand::Running(None));
        assert!(
            matches!(run(json!({"state": "failed", "failure": "conflict"})), Stand::Failed(w) if w.contains("conflicts"))
        );
    }

    #[test]
    fn checks_add_up() {
        let c = |f: i64, p: i64, t: i64| {
            checks_of(&json!({"checks": {"failing": f, "pending": p, "total": t}}))
        };
        assert_eq!(c(1, 1, 3), "failed");
        assert_eq!(c(0, 1, 3), "pending");
        assert_eq!(c(0, 0, 3), "passed");
        assert_eq!(c(0, 0, 0), "none");
    }
}
