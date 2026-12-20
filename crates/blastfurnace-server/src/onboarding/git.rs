// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Signing up with a Git account (feature `signup.git`): a person gives a
//! token of theirs for a forge the admin listed, the server asks the forge
//! who it belongs to and whether they are in one of the organizations, or
//! may write to one of the repositories, that the admin named.
//!
//! The token is used for those few GETs and dropped: never stored, never
//! logged, never put in an error, and sent only to the listed host
//! (`outbound.rs`: address checked and pinned, no redirects, no proxy).
//! An account is known by the forge's number for it, not its name, which
//! can change hands. A forge's word about mail addresses isn't used, so a
//! ticket from here opens no invites and links no address.

use super::*;
use crate::outbound::{self, Lan};
use axum::extract::ConnectInfo;
use axum::routing::post;
use std::time::Duration;

const KINDS: &[&str] = &["github", "gitea", "forgejo", "gitlab", "gitcafe"];
const MAX_ANSWER: usize = 1024 * 1024;

/// A forge whose accounts may sign in.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Host {
    /// `git.example.com`, with the port if it isn't 443.
    pub host: String,
    /// github, gitea, forgejo, gitlab or gitcafe.
    pub kind: String,
    /// Where it is on the web; `https://` and the host unless given.
    pub url: String,
    /// Members of these organizations (or GitLab groups) may register.
    pub orgs: Vec<String>,
    /// People who may write to these repositories may register.
    pub repos: Vec<String>,
}

/// A path such as `org` or `group/sub/repo`, safe to put in an address.
fn clean_path(p: &str, min: usize) -> Result<String> {
    let p = p.trim().trim_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = p.split('/').collect();
    ensure!(
        p.len() <= 250
            && parts.len() >= min
            && parts.iter().all(|x| {
                !x.is_empty()
                    && *x != "."
                    && *x != ".."
                    && x.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            }),
        "invalid: {p:?} isn't the path of an organization or repository"
    );
    Ok(p.to_string())
}

impl Host {
    pub fn checked(&self, lan: &Lan) -> Result<Host> {
        let url = if self.url.trim().is_empty() {
            format!("https://{}", self.host.trim())
        } else {
            self.url.trim().to_string()
        };
        let u = outbound::check_url(&url, cfg!(debug_assertions), lan)?;
        let url = format!(
            "{}{}",
            u.origin().ascii_serialization(),
            u.path().trim_end_matches('/')
        );
        let host = crate::forge_write::host_of(&url);
        let kind = match self.kind.trim().to_ascii_lowercase() {
            k if k.is_empty() && host == "github.com" => "github".to_string(),
            k if k.is_empty() && host == "gitlab.com" => "gitlab".to_string(),
            k if k.is_empty() && host == "git.cafe" => "gitcafe".to_string(),
            k => k,
        };
        ensure!(
            KINDS.contains(&kind.as_str()),
            "invalid: kind of {host} is github, gitea, forgejo, gitlab or gitcafe"
        );
        // There is one GitCafe (debug builds: or a stand-in for it here).
        ensure!(
            kind != "gitcafe" || crate::forge_gitcafe::is_home(&url),
            "invalid: GitCafe is at https://git.cafe"
        );
        let min = if matches!(kind.as_str(), "gitlab") {
            1
        } else {
            0
        };
        let orgs = self
            .orgs
            .iter()
            .map(|o| {
                let o = clean_path(o, 1)?;
                ensure!(
                    min == 1 || !o.contains('/'),
                    "invalid: {o:?} isn't an organization"
                );
                Ok(o)
            })
            .collect::<Result<Vec<_>>>()?;
        let repos = self
            .repos
            .iter()
            .map(|r| clean_path(r, 2))
            .collect::<Result<Vec<_>>>()?;
        // Anyone can have an account on a public forge: naming only the
        // host would open registration to all of them.
        ensure!(
            !orgs.is_empty() || !repos.is_empty(),
            "invalid: name the organizations or repositories on {host} whose people may register"
        );
        ensure!(
            orgs.len() + repos.len() <= 20,
            "invalid: name at most 20 organizations and repositories on {host}"
        );
        Ok(Host {
            host,
            kind,
            url,
            orgs,
            repos,
        })
    }

    /// What an app needs to ask for a token. Not who may register.
    pub fn public(&self) -> Value {
        let (scopes, page): (&[&str], &str) = match self.kind.as_str() {
            "github" => (&["read:user", "read:org"], "/settings/tokens"),
            "gitlab" => (&["read_api"], "/-/user_settings/personal_access_tokens"),
            // The Settings page has the tokens; its own address isn't documented.
            "gitcafe" if self.repos.is_empty() => (&["Organizations: Read"], "/settings"),
            "gitcafe" => (
                &["Organizations: Read", "Repository administration"],
                "/settings",
            ),
            _ => (
                &["read:user", "read:organization", "read:repository"],
                "/user/settings/applications",
            ),
        };
        json!({"host": self.host, "kind": self.kind, "url": self.url, "scopes": scopes,
            "token_url": format!("{}{page}", self.url)})
    }

    fn api(&self) -> String {
        crate::forge_write::api_base(
            if self.kind == "forgejo" {
                "gitea"
            } else {
                &self.kind
            },
            &self.url,
        )
    }
}

/// GETs one path of the forge's API as the token's owner. Errors name the
/// host and status only.
async fn get(h: &Host, lan: &Lan, token: &str, path: &str) -> Result<Option<Value>> {
    let dev = cfg!(debug_assertions);
    let url = outbound::check_url(&format!("{}{path}", h.api()), dev, lan)?;
    let http = outbound::client(&url, dev, lan, Duration::from_secs(10)).await?;
    let mut auth = reqwest::header::HeaderValue::from_str(&match h.kind.as_str() {
        "gitea" | "forgejo" => format!("token {token}"),
        _ => format!("Bearer {token}"),
    })
    .map_err(|_| anyhow::anyhow!("invalid: that isn't a token"))?;
    auth.set_sensitive(true);
    let r = http
        .get(url)
        .header("authorization", auth)
        .header("accept", "application/json")
        .header("user-agent", "blastfurnace")
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("unreachable: {} didn't answer", h.host))?;
    match r.status().as_u16() {
        200 => Ok(Some(outbound::json_capped(r, MAX_ANSWER).await)),
        401 => bail!("forbidden: {} doesn't accept that token", h.host),
        403 | 404 => Ok(None),
        n => bail!("unreachable: {} answered {n}", h.host),
    }
}

struct Who {
    id: String,
    login: String,
    name: String,
}

async fn who(h: &Host, lan: &Lan, token: &str) -> Result<Who> {
    if h.kind == "gitcafe" {
        return gitcafe_who(h, lan, token).await;
    }
    let u = get(h, lan, token, "/user").await?.with_context(|| {
        format!(
            "forbidden: that token may not say whose it is on {}; make one with the scopes asked for",
            h.host
        )
    })?;
    let id = u["id"]
        .as_i64()
        .filter(|n| *n > 0)
        .with_context(|| format!("unreachable: {} didn't say whose token that is", h.host))?;
    let login = u["login"].as_str().or(u["username"].as_str()).unwrap_or("");
    let name = u["name"].as_str().or(u["full_name"].as_str()).unwrap_or("");
    Ok(Who {
        id: id.to_string(),
        login: crate::desk::clip(login, 100),
        name: crate::desk::clip(name, 100),
    })
}

/// GitCafe knows an account by its `actorId`, which never changes and is
/// never given to anyone else.
async fn gitcafe_who(h: &Host, lan: &Lan, token: &str) -> Result<Who> {
    let u = get(h, lan, token, "/auth/principal")
        .await?
        .with_context(|| format!("forbidden: {} doesn't say whose token that is", h.host))?;
    let id = u["actorId"]
        .as_str()
        .filter(|i| !i.is_empty() && i.len() <= 200)
        .with_context(|| format!("unreachable: {} didn't say whose token that is", h.host))?;
    Ok(Who {
        id: id.into(),
        login: crate::desk::clip(u["handle"].as_str().unwrap_or(""), 100),
        name: crate::desk::clip(u["displayName"].as_str().unwrap_or(""), 100),
    })
}

/// A cursor-paged GitCafe list; None when the token may not read it.
async fn gitcafe_list(
    h: &Host,
    lan: &Lan,
    token: &str,
    path: &str,
    mut each: impl FnMut(&Value) -> bool,
) -> Result<Option<bool>> {
    let mut after = String::new();
    for _ in 0..40 {
        let Some(v) = get(h, lan, token, &format!("{path}?limit=50{after}")).await? else {
            return Ok(None);
        };
        if v["items"].as_array().into_iter().flatten().any(&mut each) {
            return Ok(Some(true));
        }
        match v["next"].as_str() {
            Some(n) => after = format!("&after={}", crate::forge_write::gitlab_project(n)),
            None => break,
        }
    }
    Ok(Some(false))
}

/// GitCafe has no "am I a member": the lists are read and the person's own
/// id looked for. An outside collaborator isn't a member. A repository
/// lists the people given access to it directly; access through an
/// organization or team isn't there, so name the organization for those.
async fn gitcafe_allowed(h: &Host, lan: &Lan, token: &str, w: &Who) -> Result<bool> {
    const MEMBER: &[&str] = &[
        "org-owner",
        "org-admin",
        "org-member-read",
        "org-member-write",
        "org-member-none",
    ];
    const WRITER: &[&str] = &["repo-writer", "repo-maintainer", "repo-admin"];
    let orgs = h
        .orgs
        .iter()
        .map(|o| (format!("/orgs/{o}/members/"), MEMBER));
    let repos = h
        .repos
        .iter()
        .map(|r| (format!("/repos/{r}/collaborators/"), WRITER));
    for (path, roles) in orgs.chain(repos) {
        let mine = |m: &Value| {
            m["actorId"] == w.id.as_str() && m["role"].as_str().is_some_and(|r| roles.contains(&r))
        };
        if gitcafe_list(h, lan, token, &path, mine).await? == Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the token's owner meets the admin's rule.
async fn allowed(h: &Host, lan: &Lan, token: &str, w: &Who) -> Result<bool> {
    use crate::forge_write::gitlab_project as enc;
    match h.kind.as_str() {
        "gitcafe" => return gitcafe_allowed(h, lan, token, w).await,
        "github" => {
            for o in &h.orgs {
                let m = get(h, lan, token, &format!("/user/memberships/orgs/{o}")).await?;
                if m.is_some_and(|m| m["state"] == "active") {
                    return Ok(true);
                }
            }
        }
        "gitlab" => {
            for (kind, list, least) in [("groups", &h.orgs, 10), ("projects", &h.repos, 30)] {
                for p in list {
                    let m = get(
                        h,
                        lan,
                        token,
                        &format!("/{kind}/{}/members/all/{}", enc(p), w.id),
                    )
                    .await?;
                    if m.is_some_and(|m| {
                        m["access_level"].as_i64().unwrap_or(0) >= least
                            && m["state"].as_str().unwrap_or("active") == "active"
                            && m["id"].as_i64().is_some_and(|i| i.to_string() == w.id)
                    }) {
                        return Ok(true);
                    }
                }
            }
            return Ok(false);
        }
        _ if !h.orgs.is_empty() => {
            for page in 1..=20 {
                let Some(v) =
                    get(h, lan, token, &format!("/user/orgs?limit=50&page={page}")).await?
                else {
                    break;
                };
                let list = v.as_array().cloned().unwrap_or_default();
                if list.iter().any(|o| {
                    let n = o["username"].as_str().or(o["name"].as_str()).unwrap_or("");
                    h.orgs.iter().any(|x| x.eq_ignore_ascii_case(n))
                }) {
                    return Ok(true);
                }
                if list.len() < 50 {
                    break;
                }
            }
        }
        _ => {}
    }
    for r in &h.repos {
        let v = get(h, lan, token, &format!("/repos/{r}")).await?;
        if v.is_some_and(|v| v["permissions"]["push"] == true) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn listed(s: &Store, host: &str) -> Result<Host> {
    let host = host.trim();
    let host = if host.contains("://") {
        crate::forge_write::host_of(host)
    } else {
        host.trim_end_matches('/').to_ascii_lowercase()
    };
    settings(s)
        .git
        .into_iter()
        .find(|h| h.host == host)
        .context("forbidden: this server doesn't take sign-ins from that Git host")
}

fn check_token(t: &str) -> Result<String> {
    let t = t.trim();
    ensure!(
        (8..=1024).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: that isn't a token"
    );
    Ok(t.to_string())
}

/// Not `Debug`: it holds a token.
#[derive(Deserialize)]
struct VerifyB {
    host: String,
    token: String,
}

/// Trades a token for a forge the admin listed for a ticket. The token isn't kept.
async fn r_verify(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<VerifyB>,
) -> ApiResult {
    limit_network(&srv, "git-verify", &addr, &h, 10, 15)?;
    limit(&srv, "git-verify", "all", 600, 60)?;
    let s2 = srv.clone();
    let (host, lan) = blocking(move || {
        s2.with_store(|s| {
            tidy(s)?;
            Ok((listed(s, &b.host)?, Lan::of(s)))
        })
    })
    .await?;
    let token = check_token(&b.token)?;
    let w = who(&host, &lan, &token).await?;
    let ok = allowed(&host, &lan, &token, &w).await?;
    drop(token);
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let (t, until) = issue_ticket(s, None, Some((&host.host, &w.id, &w.login)), ok)?;
                let mut v = ticket_answer(&srv, s, &t, until)?;
                v["git"] = json!({"host": host.host, "login": w.login, "name": w.name});
                Ok(v)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct PeopleB {
    /// `https://git.example.com/owner/repo`, or `host/owner/repo`.
    repo: String,
    /// A token for this call only; without one, your linked token for the
    /// forge or the one on the space's connection.
    #[serde(default)]
    token: Option<String>,
}

/// The repository's host and path, and a token to ask with. Server admins,
/// and people who may add members to a space connected to the repository.
fn people_access(s: &Store, me: &str, b: &PeopleB) -> Result<(Host, String, String)> {
    let full = b.repo.trim().trim_end_matches('/');
    let rest = full.split_once("://").map_or(full, |x| x.1);
    let (host, path) = rest
        .split_once('/')
        .context("invalid: repo is https://host/owner/repo")?;
    let h = listed(s, host)?;
    // A forge under a path (https://example.com/git/owner/repo).
    let base = h
        .url
        .split_once("://")
        .and_then(|x| x.1.split_once('/'))
        .map(|x| format!("{}/", x.1))
        .unwrap_or_default();
    let path = clean_path(path.strip_prefix(base.as_str()).unwrap_or(path), 2)?;
    let mut q = s.conn().prepare(
        "SELECT space, repo_url, api_token FROM srv_hooks WHERE repo = ?1 COLLATE NOCASE",
    )?;
    let hooks: Vec<(String, Option<String>, Option<String>)> = q
        .query_map([&path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut hook_token = None;
    let mut may = db::is_admin(s, me)?;
    for (space, url, token) in hooks {
        if crate::forge_write::host_of(url.as_deref().unwrap_or("")) == h.host
            && crate::perms::can(s, me, &space, "manage.members")?
        {
            may = true;
            hook_token = hook_token.or(token);
        }
    }
    ensure!(
        may,
        "forbidden: only server admins, and admins of a space connected to that repository, can list its people"
    );
    let token = match &b.token {
        Some(t) => Some(check_token(t)?),
        None => s
            .conn()
            .query_row(
                "SELECT token FROM srv_forge_tokens WHERE account = ?1 AND host = ?2",
                [me, &h.host],
                |r| r.get(0),
            )
            .optional()?
            .or(hook_token),
    };
    let token = token.with_context(|| {
        format!(
            "invalid: give a token for {} that may read the repository's collaborators",
            h.host
        )
    })?;
    Ok((h, path, token))
}

/// Lists a repository's collaborators, to invite them.
async fn r_people(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PeopleB>) -> ApiResult {
    use crate::forge_write::gitlab_project as enc;
    let a = in_person(&srv, &h).await?;
    limit(&srv, "git-people", &a.account, 20, 10)?;
    let s2 = srv.clone();
    let ((host, path, token), lan) =
        blocking(move || s2.with_store(|s| Ok((people_access(s, &a.account, &b)?, Lan::of(s)))))
            .await?;
    let mut out = vec![];
    if host.kind == "gitcafe" {
        let each = |u: &Value| {
            let login = u["handle"].as_str().unwrap_or("");
            if !login.is_empty() && out.len() < 1000 {
                out.push(json!({"login": crate::desk::clip(login, 100),
                    "name": crate::desk::clip(u["displayName"].as_str().unwrap_or(""), 100),
                    "email": null}));
            }
            false
        };
        let p = format!("/repos/{path}/collaborators/");
        if gitcafe_list(&host, &lan, &token, &p, each).await?.is_none() {
            return Err(anyhow::anyhow!(
                "forbidden: that token may not list the collaborators of {path} on {}",
                host.host
            )
            .into());
        }
        return Ok(Json(
            json!({"repo": format!("{}/{path}", host.url), "people": out}),
        ));
    }
    for page in 1..=10 {
        let p = match host.kind.as_str() {
            "gitlab" => format!(
                "/projects/{}/members/all?per_page=100&page={page}",
                enc(&path)
            ),
            "github" => format!("/repos/{path}/collaborators?per_page=100&page={page}"),
            _ => format!("/repos/{path}/collaborators?limit=50&page={page}"),
        };
        let Some(v) = get(&host, &lan, &token, &p).await? else {
            return Err(anyhow::anyhow!(
                "forbidden: that token may not list the collaborators of {path} on {}",
                host.host
            )
            .into());
        };
        let list = v.as_array().cloned().unwrap_or_default();
        let n = list.len();
        for u in list {
            let login = u["login"].as_str().or(u["username"].as_str()).unwrap_or("");
            if login.is_empty() || u["type"] == "Bot" || u["bot"] == true {
                continue;
            }
            let name = u["full_name"].as_str().or(u["name"].as_str()).unwrap_or("");
            // Only addresses people show; forges fill in no-reply ones.
            let email = u["email"]
                .as_str()
                .filter(|e| crate::desk::valid_email(e) && !e.contains("noreply"));
            out.push(json!({"login": crate::desk::clip(login, 100), "name": crate::desk::clip(name, 100), "email": email}));
        }
        if n < if matches!(host.kind.as_str(), "gitlab" | "github") {
            100
        } else {
            50
        } {
            break;
        }
    }
    Ok(Json(
        json!({"repo": format!("{}/{path}", host.url), "people": out}),
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/signin/git", post(r_verify))
        .route("/v1/git/people", post(r_people))
}
