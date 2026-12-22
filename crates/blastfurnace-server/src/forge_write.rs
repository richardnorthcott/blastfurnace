// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forge write-back: act on a pull request or issue from its post.
//!
//! A post that a forge webhook made (a Change or a Request) is linked to its
//! pull request or issue. From the post, a member can comment, close,
//! reopen or add labels, and the server makes the call on the forge's API:
//! with the person's own token for that forge if they linked one, so the
//! forge shows them as the author, or else with the token a space admin set
//! on the connection, in which case the comment says who wrote it. Every
//! comment goes through the secret firewall first, and every call is in the
//! audit log. Comments the server posted aren't echoed back into the thread
//! when the forge's webhook reports them.
//!
//! Gitea, Forgejo and GitHub (including GitHub Enterprise) are supported,
//! and GitLab; GitCafe's calls are in `forge_gitcafe`.
//! Posts from Radicle are handed to `radicle::act`, which runs `rad`.
//! Merging and reviewing pull requests are in `forge_prs`.

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{post, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forge_tokens(
    account TEXT NOT NULL,
    host TEXT NOT NULL,
    token TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(account, host)
);
CREATE TABLE IF NOT EXISTS srv_forge_sent(
    hook TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    PRIMARY KEY(hook, remote_id)
);
"#;

pub const ACTIONS: [&str; 6] = ["comment", "close", "reopen", "label", "merge", "review"];

/// `https://git.example/sub` from `https://git.example/sub/owner/repo`.
fn web_base(repo_url: &str, repo: &str) -> String {
    repo_url
        .trim_end_matches('/')
        .strip_suffix(repo)
        .unwrap_or(repo_url)
        .trim_end_matches('/')
        .to_string()
}

/// The host part of a web address, which personal tokens are keyed by.
/// Read by the parser the requests use, so both see the same host; empty
/// when it isn't a web address (or carries a user name).
pub fn host_of(url: &str) -> String {
    let url = url.trim();
    let u = match url.contains("://") {
        true => reqwest::Url::parse(url),
        false => reqwest::Url::parse(&format!("https://{url}")),
    };
    match u {
        Ok(u)
            if matches!(u.scheme(), "https" | "http")
                && u.username().is_empty()
                && u.password().is_none() =>
        {
            match (u.host_str(), u.port()) {
                (Some(h), Some(p)) => format!("{h}:{p}"),
                (Some(h), None) => h.to_string(),
                _ => String::new(),
            }
        }
        _ => String::new(),
    }
}

/// A repository's web address, as it is kept: the scheme, host and path,
/// with nothing a request would read differently.
pub(crate) fn clean_repo_url(url: &str) -> Result<String> {
    let bad = "invalid: the repository address must be like https://git.example/owner/repo";
    let u = reqwest::Url::parse(url.trim()).ok().context(bad)?;
    ensure!(
        !host_of(url).is_empty()
            && url.trim().starts_with(&format!("{}://", u.scheme()))
            && u.query().is_none()
            && u.fragment().is_none(),
        bad
    );
    Ok(u.as_str()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_string())
}

/// The address a delivery may set on its connection. Tokens go to the
/// connection's host, so once that is known a delivery changes the
/// repository's path at most (a rename), never the scheme or host.
pub(crate) fn delivered_url(known: Option<&str>, sent: Option<&str>) -> Option<String> {
    let sent = clean_repo_url(sent?).ok()?;
    let scheme = |u: &str| u.split("://").next().unwrap_or("").to_string();
    match known {
        Some(k) if host_of(k) != host_of(&sent) || scheme(k) != scheme(&sent) => None,
        _ => Some(sent),
    }
}

/// A repository's name goes into API addresses.
fn repo_ok(repo: &str) -> bool {
    !repo.is_empty()
        && repo.len() <= 300
        && !repo
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        && !repo.contains(|c: char| c.is_whitespace() || c.is_control() || "?#%\\@:".contains(c))
}

/// Where the forge's REST API lives.
pub(crate) fn api_base(forge: &str, web: &str) -> String {
    match forge {
        "github" if host_of(web) == "github.com" => "https://api.github.com".into(),
        "github" => format!("{web}/api/v3"),
        "gitlab" => format!("{web}/api/v4"),
        "gitcafe" => format!("{web}/api"),
        _ => format!("{web}/api/v1"),
    }
}

/// One call to make on the forge.
#[derive(Debug, PartialEq)]
pub struct Call {
    pub method: &'static str,
    pub url: String,
    pub body: Value,
}

/// The API call for an action on issue or pull request `number` of `repo`.
/// Gitea and GitHub both treat pull requests as issues for comments,
/// state and labels.
pub fn plan(api: &str, repo: &str, number: i64, action: &str, b: &Value) -> Result<Call> {
    let issue = format!("{api}/repos/{repo}/issues/{number}");
    Ok(match action {
        "comment" => Call {
            method: "POST",
            url: format!("{issue}/comments"),
            body: json!({ "body": b["body"] }),
        },
        "close" | "reopen" => Call {
            method: "PATCH",
            url: issue,
            body: json!({ "state": if action == "close" { "closed" } else { "open" } }),
        },
        "label" => Call {
            method: "POST",
            url: format!("{issue}/labels"),
            body: json!({ "labels": b["labels"] }),
        },
        other => bail!("invalid: action is comment, close, reopen or label, not {other}"),
    })
}

/// The same on GitLab, where merge requests (`!`) and issues (`#`) are
/// separate, projects are named by their URL-encoded path, and labels are
/// added with a PUT.
pub fn plan_gitlab(
    api: &str,
    repo: &str,
    mr: bool,
    iid: i64,
    action: &str,
    b: &Value,
) -> Result<Call> {
    let project = gitlab_project(repo);
    let item = format!(
        "{api}/projects/{project}/{}/{iid}",
        if mr { "merge_requests" } else { "issues" }
    );
    Ok(match action {
        "comment" => Call {
            method: "POST",
            url: format!("{item}/notes"),
            body: json!({ "body": b["body"] }),
        },
        "close" | "reopen" => Call {
            method: "PUT",
            url: item,
            body: json!({ "state_event": action }),
        },
        "label" => Call {
            method: "PUT",
            url: item,
            body: json!({ "add_labels": b["labels"].as_array().map(|l| {
                l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")
            }) }),
        },
        other => bail!("invalid: action is comment, close, reopen or label, not {other}"),
    })
}

/// A GitLab project's path as its API names it (URL-encoded).
pub(crate) fn gitlab_project(repo: &str) -> String {
    repo.bytes()
        .map(|c| match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (c as char).to_string(),
            _ => format!("%{c:02X}"),
        })
        .collect()
}

pub(crate) struct Target {
    pub(crate) hook: String,
    pub(crate) space: String,
    /// A pull or merge request, not an issue.
    pub(crate) pr: bool,
    /// A GitLab merge request (`!`), not an issue.
    pub(crate) mr: bool,
    pub(crate) forge: String,
    pub(crate) repo: String,
    pub(crate) number: i64,
    pub(crate) api: String,
    pub(crate) token: String,
    pub(crate) personal: bool,
    pub(crate) who: String,
    /// GitCafe: the id of the connected repository, once it is known.
    pub(crate) repo_id: Option<String>,
    /// Private hosts a server admin lets the server reach.
    pub(crate) lan: crate::outbound::Lan,
}

impl Target {
    /// `owner/repo#7` or `group/project!7`.
    pub(crate) fn name(&self) -> String {
        format!(
            "{}{}{}",
            self.repo,
            if self.mr { "!" } else { "#" },
            self.number
        )
    }

    /// Signs text written through the connection's token with who wrote
    /// it; with the person's own token the forge already shows them.
    pub(crate) fn sign(&self, body: &str) -> String {
        match (self.personal, body.is_empty()) {
            (true, _) => body.to_string(),
            (false, true) => format!("**{}** (from Blastfurnace)", self.who),
            (false, false) => format!("**{}** (from Blastfurnace):\n\n{body}", self.who),
        }
    }
}

/// Works out where an action on `post` goes and with which token, after
/// checking the actor may act on it.
pub(crate) fn target(s: &Store, actor: &str, post: &str) -> Result<Target> {
    let (hook, key, kind): (String, String, String) = s
        .conn()
        .query_row(
            "SELECT l.hook, l.key, l.kind FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
             WHERE l.post = ?1 AND l.kind IN ('pr', 'issue')",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("invalid: that post isn't linked to a pull request or issue")?;
    let mr = key.contains('!');
    let (repo, number) = key
        .rsplit_once(if mr { '!' } else { '#' })
        .and_then(|(r, n)| Some((r.to_string(), n.parse::<i64>().ok()?)))
        .context("invalid: that link has no issue number")?;
    let mut t = hook_target(s, actor, &hook, &repo)?;
    t.pr = kind == "pr";
    t.mr = t.forge == "gitlab" && mr;
    t.number = number;
    Ok(t)
}

/// Where an action on repository `repo` of forge connection `hook` goes,
/// and with which token, after checking the actor may act on it. The
/// target's number is 0 until the caller sets it.
pub(crate) fn hook_target(s: &Store, actor: &str, hook: &str, repo: &str) -> Result<Target> {
    let hook = hook.to_string();
    type HookRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let (space, forge, repo_url, app_token, repo_id): HookRow = s
        .conn()
        .query_row(
            "SELECT space, forge, repo_url, api_token, repo_id FROM srv_hooks WHERE id = ?1",
            [&hook],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .context("invalid: the forge connection for that post was removed")?;
    let role = s.role(&space, actor)?.context("not found")?;
    ensure!(
        matches!(role.as_str(), "member" | "reviewer" | "admin" | "owner"),
        "forbidden: guests and agents can't act on the forge"
    );
    let repo_url = repo_url.context(
        "invalid: the forge hasn't sent a delivery yet, so its address isn't known; set repo_url on the connection",
    )?;
    ensure!(
        repo_ok(repo),
        "invalid: that repository's name can't be used"
    );
    let web = web_base(&clean_repo_url(&repo_url)?, repo);
    let personal: Option<String> = s
        .conn()
        .query_row(
            "SELECT token FROM srv_forge_tokens WHERE account = ?1 AND host = ?2",
            params![actor, host_of(&web)],
            |r| r.get(0),
        )
        .optional()?;
    let (token, is_personal) = match (personal, app_token) {
        (Some(t), _) => (t, true),
        (None, Some(t)) => (t, false),
        (None, None) => bail!(
            "invalid: link your own {} token (forge_token), or ask a space admin to set one on the connection",
            host_of(&web)
        ),
    };
    let who = s.person(actor).map(|p| p.name).unwrap_or_default();
    Ok(Target {
        hook,
        space,
        pr: false,
        mr: false,
        api: api_base(&forge, &web),
        forge,
        repo: repo.to_string(),
        number: 0,
        token,
        personal: is_personal,
        who,
        repo_id,
        lan: crate::outbound::Lan::of(s),
    })
}

#[derive(Deserialize)]
pub(crate) struct ActionB {
    pub(crate) action: String,
    #[serde(default)]
    pub(crate) body: Option<String>,
    #[serde(default)]
    pub(crate) labels: Option<Vec<String>>,
    /// merge: merge, squash or rebase.
    #[serde(default)]
    pub(crate) method: Option<String>,
    /// merge: delete the pull request's branch afterwards.
    #[serde(default)]
    pub(crate) delete_branch: Option<bool>,
    /// review: approve, request_changes or comment.
    #[serde(default)]
    pub(crate) event: Option<String>,
    /// GitCafe, merge and review: the head commit the person saw; without
    /// it, the one the thread shows.
    #[serde(default)]
    pub(crate) head: Option<String>,
    /// GitCafe, merge and review: the base commit the person saw.
    #[serde(default)]
    pub(crate) base: Option<String>,
    /// merge_stack and the swarm actions: the person said yes.
    #[serde(default)]
    pub(crate) confirmed: Option<bool>,
    /// auto_merge: on (the default) or off.
    #[serde(default)]
    pub(crate) on: Option<bool>,
}

impl ActionB {
    /// A request made by the server itself (a stack or swarm, the queue).
    pub(crate) fn new(action: &str) -> Self {
        Self {
            action: action.into(),
            body: None,
            labels: None,
            method: None,
            delete_branch: None,
            event: None,
            head: None,
            base: None,
            confirmed: None,
            on: None,
        }
    }
}

/// Makes one call on the forge with the target's token, and returns what
/// it answered (`null` for an empty answer). A refusal becomes an error
/// that says what the forge said.
pub(crate) async fn send(t: &Target, call: &Call) -> Result<Value, ApiError> {
    if t.forge == crate::forge_gitcafe::FORGE {
        return crate::forge_gitcafe::send(t, call).await;
    }
    // A space admin gave the address: it is checked, and followed nowhere
    // else with the token.
    let http = crate::outbound::client_for(&call.url, &t.lan, std::time::Duration::from_secs(20))
        .await
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
    let method = reqwest::Method::from_bytes(call.method.as_bytes()).expect("known method");
    let auth_header = if t.forge == "github" || t.forge == "gitlab" {
        format!("Bearer {}", t.token)
    } else {
        format!("token {}", t.token)
    };
    let mut req = http
        .request(method, &call.url)
        .header("authorization", auth_header)
        .header(
            "user-agent",
            concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")),
        )
        .header("accept", "application/json");
    if !call.body.is_null() {
        req = req.json(&call.body);
    }
    let resp = req.send().await.map_err(|e| {
        ApiError(
            StatusCode::BAD_GATEWAY,
            format!("the forge didn't answer: {e}"),
        )
    })?;
    let status = resp.status();
    let out: Value = crate::outbound::json_capped(resp, 16 << 20).await;
    if !status.is_success() {
        let msg = out["message"]
            .as_str()
            .or(out["error"].as_str())
            .unwrap_or("")
            .to_string();
        let code = match status.as_u16() {
            401 | 403 => StatusCode::FORBIDDEN,
            404 => StatusCode::NOT_FOUND,
            405 | 406 | 409 | 422 => StatusCode::BAD_REQUEST,
            _ => StatusCode::BAD_GATEWAY,
        };
        return Err(ApiError(
            code,
            format!("the forge refused that ({status}): {msg}"),
        ));
    }
    Ok(out)
}

async fn post_action(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
    Json(b): Json<ActionB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    // Merging and reviewing pull requests (all forges, Radicle too).
    if b.action == "auto_merge" {
        return Ok(Json(
            crate::forge_prs::auto_merge(&srv, &a.account, &post, &b).await?,
        ));
    }
    if matches!(b.action.as_str(), "merge" | "review") {
        return Ok(Json(
            crate::forge_prs::act(&srv, &a.account, &post, b).await?,
        ));
    }
    // Stacks, the merge queue and swarms.
    if crate::forge_flow::ACTIONS.contains(&b.action.as_str()) {
        return Ok(Json(
            crate::forge_flow::act(&srv, &a.account, &post, b).await?,
        ));
    }
    Ok(Json(simple_action(&srv, &a.account, &post, b).await?))
}

/// Comment, close, reopen or label on the forge.
pub(crate) async fn simple_action(
    srv: &Shared,
    account: &str,
    post: &str,
    b: ActionB,
) -> Result<Value, ApiError> {
    let post = post.to_string();
    // Radicle has no REST writes; its own module runs `rad`.
    let p = post.clone();
    if srv.with_store(|s| crate::radicle::is_radicle_post(s, &p))? {
        let out = crate::radicle::act(srv, account, &post, &b.action, b.body.as_deref());
        return Ok(out.await?);
    }
    let s2 = srv.clone();
    let acct = account.to_string();
    let p = post.clone();
    let action = b.action.clone();
    // Work out the call (and firewall the text) under the store lock.
    let (t, call) = blocking(move || {
        s2.with_store(|s| {
            let t = target(s, &acct, &p)?;
            let mut req = json!({});
            match action.as_str() {
                "comment" => {
                    let body = b.body.as_deref().map(str::trim).unwrap_or("");
                    ensure!(!body.is_empty(), "invalid: a comment needs a body");
                    ensure!(body.len() <= 60_000, "invalid: that comment is too long");
                    let body = crate::guard::outbound(s, body);
                    req["body"] = json!(t.sign(&body));
                }
                "label" => {
                    let labels: Vec<String> = b
                        .labels
                        .unwrap_or_default()
                        .into_iter()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect();
                    ensure!(
                        !labels.is_empty() && labels.len() <= 20,
                        "invalid: give 1 to 20 labels"
                    );
                    req["labels"] = json!(labels);
                }
                _ => {}
            }
            let call = if t.forge == "gitlab" {
                plan_gitlab(&t.api, &t.repo, t.mr, t.number, &action, &req)?
            } else if t.forge == crate::forge_gitcafe::FORGE {
                crate::forge_gitcafe::plan(&t, &action, &req)?
            } else {
                plan(&t.api, &t.repo, t.number, &action, &req)?
            };
            Ok((t, call))
        })
    })
    .await?;

    let out = if t.forge == crate::forge_gitcafe::FORGE {
        crate::forge_gitcafe::act(&t, &call).await?
    } else {
        send(&t, &call).await?
    };
    let remote = out["id"]
        .as_i64()
        .map(|i| i.to_string())
        .or_else(|| out["id"].as_str().map(str::to_string));
    let (hook, actor, action, post2) = (
        t.hook.clone(),
        account.to_string(),
        b.action.clone(),
        post.clone(),
    );
    let srv = srv.clone();
    let target_name = t.name();
    let personal = t.personal;
    let tn = target_name.clone();
    blocking(move || {
        srv.with_store(|s| {
            if let (Some(r), "comment") = (&remote, action.as_str()) {
                s.conn().execute(
                    "INSERT OR IGNORE INTO srv_forge_sent(hook, remote_id) VALUES (?1, ?2)",
                    params![hook, r],
                )?;
            }
            db::audit(
                s,
                &actor,
                "forge_write",
                &format!(
                    "{action} on {tn} from {post2} ({} token)",
                    if personal { "own" } else { "connection" }
                ),
            )
        })
    })
    .await?;
    Ok(json!({
        "ok": true,
        "target": target_name,
        "action": b.action,
        "as": if t.personal { "you" } else { "the connection" },
        "url": if out["html_url"].is_null() { out["web_url"].clone() } else { out["html_url"].clone() },
    }))
}

/// Whether the server itself posted this forge comment (so the webhook
/// that reports it isn't turned into a duplicate note).
pub fn sent_by_us(s: &Store, hook: &str, remote_id: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_forge_sent WHERE hook = ?1 AND remote_id = ?2",
            params![hook, remote_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[derive(Deserialize)]
struct TokenB {
    /// For a personal token: the forge's address or host, such as
    /// `https://github.com` or `git.example`.
    #[serde(default)]
    host: Option<String>,
    /// None removes it.
    token: Option<String>,
}

fn check_token(t: &str) -> Result<String> {
    let t = t.trim();
    ensure!(
        (8..=512).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: that doesn't look like an API token"
    );
    Ok(t.to_string())
}

/// Link (or unlink) your own token for a forge host.
async fn put_my_token(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<TokenB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let host = host_of(b.host.as_deref().unwrap_or("").trim());
                ensure!(!host.is_empty(), "invalid: say which forge (host)");
                match b.token.as_deref() {
                    Some(t) => {
                        s.conn().execute(
                            "INSERT INTO srv_forge_tokens(account, host, token, at) VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT(account, host) DO UPDATE SET token = excluded.token, at = excluded.at",
                            params![a.account, host, check_token(t)?, blastfurnace_proto::now_ms()],
                        )?;
                        db::audit(s, &a.account, "forge_token_linked", &host)?;
                    }
                    None => {
                        s.conn().execute(
                            "DELETE FROM srv_forge_tokens WHERE account = ?1 AND host = ?2",
                            params![a.account, host],
                        )?;
                        db::audit(s, &a.account, "forge_token_removed", &host)?;
                    }
                }
                Ok(json!({ "ok": true, "host": host }))
            })
        })
        .await?,
    ))
}

/// The forge hosts you've linked a token for (never the tokens).
async fn get_my_tokens(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let mut q = s
                    .conn()
                    .prepare("SELECT host, at FROM srv_forge_tokens WHERE account = ?1 ORDER BY host")?;
                let v: Vec<Value> = q
                    .query_map([&a.account], |r| {
                        Ok(json!({ "host": r.get::<_, String>(0)?, "linked_at": r.get::<_, i64>(1)? }))
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(json!(v))
            })
        })
        .await?,
    ))
}

/// Set (or clear) the token a connection uses when someone hasn't linked
/// their own. Space admins only.
async fn put_hook_token(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<TokenB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space: String = s
                    .conn()
                    .query_row("SELECT space FROM srv_hooks WHERE id = ?1", [&id], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .context("not found")?;
                let role = s.role(&space, &a.account)?.context("not found")?;
                ensure!(
                    role == "owner" || role == "admin",
                    "forbidden: only space admins can set the connection's token"
                );
                let token = b.token.as_deref().map(check_token).transpose()?;
                s.conn().execute(
                    "UPDATE srv_hooks SET api_token = ?2 WHERE id = ?1",
                    params![id, token],
                )?;
                db::audit(
                    s,
                    &a.account,
                    if token.is_some() {
                        "hook_token_set"
                    } else {
                        "hook_token_cleared"
                    },
                    &id,
                )?;
                Ok(json!({ "ok": true }))
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/forge/{post}/action", post(post_action))
        .route("/v1/forge/token", put(put_my_token).get(get_my_tokens))
        .route("/v1/hooks/{id}/token", put(put_hook_token))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The review's attack: an address that splits as github.com but is
    /// evil.example to the HTTP client.
    #[test]
    fn a_token_goes_only_to_the_host_it_is_for() {
        let odd = "https:evil.example/?://github.com/o/r";
        assert_eq!(host_of(odd), "evil.example");
        for bad in [
            odd,
            "https://github.com@evil.example/o/r",
            "https://user:pw@github.com/o/r",
            "https:\\\\evil.example/o/r",
            "https://github.com/o/r?x",
            "https://github.com/o/r#x",
            "ftp://github.com/o/r",
            "",
        ] {
            assert!(clean_repo_url(bad).is_err(), "{bad}");
        }
        assert_eq!(host_of("https://github.com@evil.example/o/r"), "");
        assert_eq!(host_of("git.example"), "git.example");
        assert_eq!(host_of("http://10.0.0.5:3000/o/r"), "10.0.0.5:3000");
        let known = Some("https://git.example/o/r");
        // A rename is taken; another host, or no encryption, isn't.
        assert_eq!(
            delivered_url(known, Some("https://git.example/o/new")).as_deref(),
            Some("https://git.example/o/new")
        );
        for bad in ["https://evil.example/o/r", "http://git.example/o/r", odd] {
            assert_eq!(delivered_url(known, Some(bad)), None, "{bad}");
        }
        assert!(delivered_url(None, Some(odd)).is_none());
        assert!(repo_ok("group/sub/project") && repo_ok("o/r.js"));
        for bad in ["../admin", "o/..", "o/r?x", "o/r#x", "a//b", ""] {
            assert!(!repo_ok(bad), "{bad}");
        }
    }

    #[test]
    fn addresses_and_calls() {
        assert_eq!(
            web_base("https://git.example/sub/enfour/butter", "enfour/butter"),
            "https://git.example/sub"
        );
        assert_eq!(
            api_base("gitea", "https://git.example"),
            "https://git.example/api/v1"
        );
        assert_eq!(
            api_base("github", "https://github.com"),
            "https://api.github.com"
        );
        assert_eq!(
            api_base("github", "https://ghe.example"),
            "https://ghe.example/api/v3"
        );
        assert_eq!(host_of("https://GitHub.com/x/y"), "github.com");
        let c = plan("https://api.github.com", "o/r", 7, "close", &json!({})).unwrap();
        assert_eq!(c.method, "PATCH");
        assert_eq!(c.url, "https://api.github.com/repos/o/r/issues/7");
        assert_eq!(c.body, json!({"state": "closed"}));
        let c = plan("x", "o/r", 7, "label", &json!({"labels": ["bug"]})).unwrap();
        assert_eq!(c.url, "x/repos/o/r/issues/7/labels");
        assert!(plan("x", "o/r", 7, "merge", &json!({})).is_err());
    }
}
