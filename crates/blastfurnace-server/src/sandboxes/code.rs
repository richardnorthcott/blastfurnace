// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sandbox's code, in and out, without a forge credential in the
//! sandbox: the server fetches an archive of the run's repository with the
//! token it holds, and at the end makes one commit of the changed files on
//! a new branch through the forge's API. The branch is always new and the
//! files' paths were checked (`job::safe_path`, `job::runs_outside`).

use crate::forge_write::{gitlab_project, hook_target, send, Call, Target};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine as _;
use blastfurnace_client::sandbox::job::{runs_outside, safe_path, Change, MAX_CODE, MAX_FILES};
use blastfurnace_engine::Store;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The code a run works on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    pub hook: String,
    pub repo: String,
    #[serde(default)]
    pub branch: Option<String>,
    /// The commit its sandbox started from, once fetched.
    #[serde(default)]
    pub base: Option<String>,
}

/// The connection of a space that `repo` (`owner/name`) came through;
/// without a name, the only one the space has.
pub fn connection(s: &Store, space: &str, repo: Option<&str>) -> Result<Option<(String, String)>> {
    let rows: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT id, repo FROM srv_hooks WHERE space = ?1 AND repo IS NOT NULL AND repo_url IS NOT NULL
               AND (?2 IS NULL OR lower(repo) = lower(?2)) ORDER BY created_at DESC",
        )?
        .query_map(params![space, repo], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut names: Vec<String> = rows.iter().map(|r| r.1.to_lowercase()).collect();
    names.sort();
    names.dedup();
    Ok(match names.len() {
        1 => rows.into_iter().next(),
        _ => None,
    })
}

/// A branch name safe to put in an address and a command.
pub fn ok_branch(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 200
        && !b.starts_with(['-', '/', '.'])
        && !b.ends_with(['/', '.'])
        && !b.contains("..")
        && !b.contains("//")
        && b.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'/' | b'-' | b'_' | b'.' | b'+' | b'#')
        })
}

pub(crate) fn target(s: &Store, who: &str, r: &Repo) -> Result<Target> {
    hook_target(s, who, &r.hook, &r.repo)
}

fn enc(s: &str) -> String {
    gitlab_project(s)
}

fn repo_url(t: &Target) -> String {
    if t.forge == "gitlab" {
        format!("{}/projects/{}", t.api, gitlab_project(&t.repo))
    } else {
        format!("{}/repos/{}", t.api, t.repo)
    }
}

async fn call(t: &Target, method: &'static str, url: String, body: Value) -> Result<Value> {
    send(t, &Call { method, url, body })
        .await
        .map_err(|e| anyhow!("{}", e.1))
}

fn sha(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|s| (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
        .context("the forge didn't say which commit that is")
}

/// The branch (the default one, unless named) and its latest commit.
async fn tip(t: &Target, branch: Option<&str>) -> Result<(String, String)> {
    let r = repo_url(t);
    let branch = match branch {
        Some(b) => b.to_string(),
        None => call(t, "GET", r.clone(), Value::Null).await?["default_branch"]
            .as_str()
            .context("the repository has no default branch")?
            .to_string(),
    };
    ensure!(
        ok_branch(&branch),
        "invalid: {branch:?} isn't a branch name"
    );
    let url = match t.forge.as_str() {
        "gitlab" => format!("{r}/repository/branches/{}", enc(&branch)),
        _ => format!("{r}/branches/{}", enc(&branch)),
    };
    let v = call(t, "GET", url, Value::Null).await?;
    // GitHub says `sha`, the others `id`.
    let c = sha(&v["commit"]["sha"]).or_else(|_| sha(&v["commit"]["id"]))?;
    Ok((branch, c))
}

/// An archive of the code as it is now, with the branch and commit noted
/// in `r`.
pub(crate) async fn fetch(t: &Target, r: &mut Repo) -> Result<Vec<u8>> {
    let (branch, base) = tip(t, r.branch.as_deref()).await?;
    let u = repo_url(t);
    let url = match t.forge.as_str() {
        "gitlab" => format!("{u}/repository/archive.tar.gz?sha={base}"),
        "github" => format!("{u}/tarball/{base}"),
        _ => format!("{u}/archive/{base}.tar.gz"),
    };
    let auth = match t.forge.as_str() {
        "github" | "gitlab" => format!("Bearer {}", t.token),
        _ => format!("token {}", t.token),
    };
    // GitHub sends us on to another host; the token doesn't go there (the
    // client drops it when the host changes).
    let mut resp = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(240))
        .user_agent(concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")))
        .build()?
        .get(url)
        .header("authorization", auth)
        .send()
        .await
        .map_err(|_| anyhow!("the forge didn't send the code"))?;
    ensure!(
        resp.status().is_success(),
        "the forge refused to send the code ({})",
        resp.status()
    );
    let mut out = Vec::new();
    while let Some(b) = resp
        .chunk()
        .await
        .map_err(|_| anyhow!("the code was cut off"))?
    {
        ensure!(
            out.len() + b.len() <= MAX_CODE,
            "invalid: the code is larger than {} MB packed",
            MAX_CODE >> 20
        );
        out.extend_from_slice(&b);
    }
    ensure!(
        out.starts_with(&[0x1f, 0x8b]),
        "the forge didn't send an archive"
    );
    r.branch = Some(branch);
    r.base = Some(base);
    Ok(out)
}

/// Puts the changes on a new branch, as one commit.
pub(crate) async fn push(
    t: &Target,
    r: &Repo,
    branch: &str,
    message: &str,
    changes: &[Change],
) -> Result<()> {
    ensure!(
        !changes.is_empty() && changes.len() <= MAX_FILES,
        "invalid: 1 to {MAX_FILES} changed files"
    );
    ensure!(ok_branch(branch), "invalid: bad branch name");
    // Checked when they came out; a node's are checked only here.
    for c in changes {
        ensure!(safe_path(&c.path), "invalid: a file has an unsafe name");
        ensure!(
            !runs_outside(&c.path),
            "invalid: {} is something the forge would run; push it yourself",
            c.path
        );
        ensure!(
            c.old.is_empty() || sha(&json!(c.old)).is_ok(),
            "invalid: bad blob id"
        );
    }
    let base = r.base.as_deref().context("the run had no code")?;
    let from = r.branch.as_deref().context("the run had no branch")?;
    let u = repo_url(t);
    match t.forge.as_str() {
        "github" => {
            let commit = call(t, "GET", format!("{u}/git/commits/{base}"), Value::Null).await?;
            let mut tree = vec![];
            for c in changes {
                let mode = if c.executable { "100755" } else { "100644" };
                let id = match &c.content {
                    None => Value::Null,
                    Some(b) => {
                        let v = call(
                            t,
                            "POST",
                            format!("{u}/git/blobs"),
                            json!({"content": B64.encode(b), "encoding": "base64"}),
                        )
                        .await?;
                        json!(sha(&v["sha"])?)
                    }
                };
                tree.push(json!({"path": c.path, "mode": mode, "type": "blob", "sha": id}));
            }
            let tree = call(
                t,
                "POST",
                format!("{u}/git/trees"),
                json!({"base_tree": sha(&commit["tree"]["sha"])?, "tree": tree}),
            )
            .await?;
            let new = call(
                t,
                "POST",
                format!("{u}/git/commits"),
                json!({"message": message, "tree": sha(&tree["sha"])?, "parents": [base]}),
            )
            .await?;
            call(
                t,
                "POST",
                format!("{u}/git/refs"),
                json!({"ref": format!("refs/heads/{branch}"), "sha": sha(&new["sha"])?}),
            )
            .await?;
        }
        "gitlab" => {
            let actions: Vec<Value> = changes
                .iter()
                .map(|c| match &c.content {
                    None => json!({"action": "delete", "file_path": c.path}),
                    Some(b) => json!({
                        "action": if c.old.is_empty() { "create" } else { "update" },
                        "file_path": c.path, "content": B64.encode(b), "encoding": "base64",
                        "execute_filemode": c.executable,
                    }),
                })
                .collect();
            call(
                t,
                "POST",
                format!("{u}/repository/commits"),
                json!({"branch": branch, "start_sha": base, "commit_message": message, "actions": actions}),
            )
            .await?;
        }
        _ => {
            // Gitea's and Forgejo's API can't say that a file is executable.
            if let Some(c) = changes
                .iter()
                .find(|c| c.content.is_some() && c.executable != c.was_executable)
            {
                bail!(
                    "{} was made executable, which this forge's API can't do",
                    c.path
                );
            }
            let files: Vec<Value> = changes
                .iter()
                .map(|c| {
                    let mut v = json!({"path": c.path, "operation": match (&c.content, c.old.is_empty()) {
                        (None, _) => "delete",
                        (_, true) => "create",
                        _ => "update",
                    }});
                    if let Some(b) = &c.content {
                        v["content"] = json!(B64.encode(b));
                    }
                    // The forge refuses when the file changed meanwhile.
                    if !c.old.is_empty() {
                        v["sha"] = json!(c.old);
                    }
                    v
                })
                .collect();
            call(
                t,
                "POST",
                format!("{u}/contents"),
                json!({"branch": from, "new_branch": branch, "message": message, "files": files}),
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names() {
        for b in ["main", "feature/x-1", "blastfurnace/abc", "v1.2"] {
            assert!(ok_branch(b), "{b}");
        }
        for b in [
            "", "-x", "../x", "a..b", "a b", "a?b", "/a", "a/", "a//b", "x\ny",
        ] {
            assert!(!ok_branch(b), "{b}");
        }
    }
}
