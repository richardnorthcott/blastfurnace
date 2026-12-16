// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forge webhooks: Gitea/Forgejo first, GitHub too (same payload shapes).
//!
//! A pull request becomes a Change post; later events (new commits, CI,
//! reviews, merge) are system comments in that post's tree, so the
//! discussion and the code's history sit together. Issues become Request
//! posts and releases Release posts. The server's own agent account signs
//! these events, so they are as verifiable as anyone's.

use crate::db::Bot;
use anyhow::{bail, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, CommentKind, Event, Op, PostState, PostType};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use sha2::Sha256;

pub struct Delivery<'a> {
    pub event: &'a str,
    pub forge: &'a str,
    pub signature: Option<&'a str>,
    pub body: &'a [u8],
}

/// Check the HMAC-SHA256 signature (Gitea: hex in X-Gitea-Signature;
/// GitHub: `sha256=` hex in X-Hub-Signature-256), in constant time.
pub fn verify(secret: &str, d: &Delivery) -> Result<()> {
    let sig = d.signature.context("forbidden: unsigned webhook")?;
    let hexsig = sig.strip_prefix("sha256=").unwrap_or(sig);
    let want = hex::decode(hexsig.trim()).context("forbidden: bad signature")?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(d.body);
    mac.verify_slice(&want)
        .map_err(|_| anyhow::anyhow!("forbidden: signature does not match"))
}

fn s<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_str().unwrap_or("")
}

fn n(v: &Value, path: &[&str]) -> i64 {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_i64().unwrap_or(0)
}

fn clip(t: &str, max: usize) -> String {
    if t.len() <= max {
        return t.to_string();
    }
    let mut end = max - 3;
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &t[..end])
}

struct Ctx<'a> {
    store: &'a mut Store,
    bot: &'a Bot,
    hook: &'a str,
    space: &'a str,
    applied: Vec<i64>,
    /// Reminders a build result made due.
    woke: usize,
}

impl Ctx<'_> {
    fn apply(&mut self, op: Op) -> Result<()> {
        let ev = Event::new(
            self.space,
            &self.bot.account,
            &self.bot.key.public().id(),
            op,
        )
        .sign(&self.bot.key);
        let a = self.store.host_apply(&ev)?;
        self.applied.push(a.seq);
        Ok(())
    }

    fn link(&self, kind: &str, key: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .conn()
            .query_row(
                "SELECT l.post FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
                 WHERE l.hook = ?1 AND l.kind = ?2 AND l.key = ?3",
                params![self.hook, kind, key],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn set_link(&self, kind: &str, key: &str, post: &str, sha: Option<&str>) -> Result<()> {
        self.store.conn().execute(
            "INSERT INTO srv_forge_links(hook, kind, key, post, sha) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(hook, kind, key) DO UPDATE SET post = excluded.post, sha = coalesce(excluded.sha, srv_forge_links.sha)",
            params![self.hook, kind, key, post, sha],
        )?;
        Ok(())
    }

    fn post_by_sha(&self, sha: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .conn()
            .query_row(
                "SELECT post FROM srv_forge_links WHERE hook = ?1 AND sha = ?2",
                params![self.hook, sha],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn pr_key(&self, post: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .conn()
            .query_row(
                "SELECT key FROM srv_forge_links WHERE hook = ?1 AND kind = 'pr' AND post = ?2",
                params![self.hook, post],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// A build result for a commit: wakes the post's when_build reminders.
    fn built(
        &mut self,
        post: &str,
        sha: &str,
        branch: &str,
        green: bool,
        what: &str,
    ) -> Result<()> {
        let key = self.pr_key(post)?;
        self.woke += crate::bellows::build_finished(
            self.store,
            post,
            sha,
            branch,
            key.as_deref(),
            green,
            what,
        )?;
        Ok(())
    }

    fn note(&mut self, post: &str, body: String) -> Result<()> {
        self.apply(Op::CommentCreate {
            comment: new_id("c"),
            post: post.to_string(),
            parent: None,
            body,
            comment_kind: CommentKind::System,
            anchor: None,
        })
    }

    fn create(
        &mut self,
        kind: &str,
        key: &str,
        post_type: PostType,
        title: String,
        body: String,
        sha: Option<&str>,
    ) -> Result<String> {
        let post = new_id("p");
        self.apply(Op::PostCreate {
            post: post.clone(),
            title: clip(&title, 290),
            body: clip(&body, 60_000),
            post_type,
            no_bump: false,
        })?;
        self.set_link(kind, key, &post, sha)?;
        Ok(post)
    }

    fn state(&mut self, post: &str, state: PostState) -> Result<()> {
        self.apply(Op::PostSetState {
            post: post.to_string(),
            state,
            answer: None,
        })
    }
}

/// What one delivery did.
pub struct Handled {
    /// Sequence numbers of the events applied.
    pub applied: Vec<i64>,
    /// Reminders it made due (a build finished).
    pub woke: usize,
}

/// Turn one delivery into events.
pub fn handle(
    store: &mut Store,
    bot: &Bot,
    hook: &str,
    space: &str,
    d: &Delivery,
) -> Result<Handled> {
    let p: Value = serde_json::from_slice(d.body).context("webhook body is not JSON")?;
    let forge = if d.forge == "github" {
        "GitHub"
    } else {
        "Gitea"
    };
    let repo = s(&p, &["repository", "full_name"]).to_string();
    let sender = s(&p, &["sender", "login"]).to_string();
    let action = s(&p, &["action"]).to_string();
    let mut cx = Ctx {
        store,
        bot,
        hook,
        space,
        applied: Vec::new(),
        woke: 0,
    };

    match d.event {
        "ping" => {}
        "pull_request" | "pull_request_sync" => {
            let pr = &p["pull_request"];
            let num = if p["number"].is_i64() {
                n(&p, &["number"])
            } else {
                n(pr, &["number"])
            };
            let key = format!("{repo}#{num}");
            let sha = s(pr, &["head", "sha"]).to_string();
            let url = s(pr, &["html_url"]);
            let title = format!("{key}: {}", s(pr, &["title"]));
            let post = match cx.link("pr", &key)? {
                Some(p) => p,
                None => {
                    let body = format!(
                        "**{}** opened [{key}]({url}) on {forge} · `{}` → `{}`\n\n{}",
                        s(pr, &["user", "login"]),
                        s(pr, &["head", "ref"]),
                        s(pr, &["base", "ref"]),
                        s(pr, &["body"])
                    );
                    let post = cx.create(
                        "pr",
                        &key,
                        PostType::Change,
                        title.clone(),
                        body,
                        Some(&sha),
                    )?;
                    if action == "opened" {
                        return Ok(Handled {
                            applied: cx.applied,
                            woke: 0,
                        });
                    }
                    post
                }
            };
            match action.as_str() {
                "closed" if pr["merged"].as_bool().unwrap_or(false) => {
                    let by = s(pr, &["merged_by", "login"]);
                    cx.note(
                        &post,
                        format!(
                            "Merged into `{}` by {}",
                            s(pr, &["base", "ref"]),
                            if by.is_empty() { &sender } else { by }
                        ),
                    )?;
                    cx.state(&post, PostState::Resolved)?;
                }
                "closed" => {
                    cx.note(&post, format!("Closed without merging by {sender}"))?;
                    cx.state(&post, PostState::Resolved)?;
                }
                "reopened" => {
                    cx.note(&post, format!("Reopened by {sender}"))?;
                    cx.state(&post, PostState::Open)?;
                }
                "synchronize" | "synchronized" => {
                    cx.set_link("pr", &key, &post, Some(&sha))?;
                    cx.note(
                        &post,
                        format!(
                            "{sender} pushed new commits; head is now `{}`",
                            &sha[..sha.len().min(10)]
                        ),
                    )?;
                }
                "edited" => cx.apply(Op::PostEdit {
                    post: post.clone(),
                    title: Some(clip(&title, 290)),
                    body: None,
                })?,
                "review_requested" => {
                    let who = s(&p, &["requested_reviewer", "login"]);
                    cx.note(
                        &post,
                        format!(
                            "{sender} asked {} for a review",
                            if who.is_empty() { "someone" } else { who }
                        ),
                    )?;
                }
                "opened" => {}
                other if !other.is_empty() => {
                    cx.note(&post, format!("{sender}: {}", other.replace('_', " ")))?
                }
                _ => {}
            }
        }
        "pull_request_review"
        | "pull_request_review_approved"
        | "pull_request_review_rejected"
        | "pull_request_review_comment" => {
            let pr = &p["pull_request"];
            let key = format!("{repo}#{}", n(pr, &["number"]));
            if let Some(post) = cx.link("pr", &key)? {
                let state = match d.event {
                    "pull_request_review_approved" => "approved".to_string(),
                    "pull_request_review_rejected" => "requested changes".to_string(),
                    _ => s(&p, &["review", "state"]).to_lowercase().replace('_', " "),
                };
                let body = s(&p, &["review", "body"]);
                let text = if body.is_empty() {
                    format!("{sender} {state}")
                } else {
                    format!("{sender} {state}:\n\n{body}")
                };
                cx.note(&post, clip(&text, 60_000))?;
            }
        }
        "issues" => {
            let is = &p["issue"];
            let key = format!("{repo}#{}", n(is, &["number"]));
            let title = format!("{key}: {}", s(is, &["title"]));
            match (cx.link("issue", &key)?, action.as_str()) {
                (None, _) => {
                    let body = format!(
                        "**{}** opened [{key}]({}) on {forge}\n\n{}",
                        s(is, &["user", "login"]),
                        s(is, &["html_url"]),
                        s(is, &["body"])
                    );
                    cx.create("issue", &key, PostType::Request, title, body, None)?;
                }
                (Some(post), "closed") => {
                    cx.note(&post, format!("Closed by {sender}"))?;
                    cx.state(&post, PostState::Resolved)?;
                }
                (Some(post), "reopened") => {
                    cx.note(&post, format!("Reopened by {sender}"))?;
                    cx.state(&post, PostState::Open)?;
                }
                (Some(post), "edited") => cx.apply(Op::PostEdit {
                    post,
                    title: Some(clip(&title, 290)),
                    body: None,
                })?,
                (Some(post), other) if !other.is_empty() => {
                    cx.note(&post, format!("{sender}: {}", other.replace('_', " ")))?
                }
                _ => {}
            }
        }
        "issue_comment" => {
            let is = &p["issue"];
            let kind = if is["pull_request"].is_object() {
                "pr"
            } else {
                "issue"
            };
            let key = format!("{repo}#{}", n(is, &["number"]));
            // Comments the server posted itself (forge write-back) are
            // already in the thread.
            let ours = crate::forge_write::sent_by_us(cx.store, hook, n(&p, &["comment", "id"]))?;
            if action == "created" && !ours {
                if let Some(post) = cx.link(kind, &key)? {
                    cx.note(
                        &post,
                        clip(
                            &format!(
                                "**{sender}** on {forge}:\n\n{}",
                                s(&p, &["comment", "body"])
                            ),
                            60_000,
                        ),
                    )?;
                }
            }
        }
        "status" => {
            let sha = s(&p, &["sha"]).to_string();
            let state = s(&p, &["state"]);
            if state != "pending" {
                if let Some(post) = cx.post_by_sha(&sha)? {
                    let url = s(&p, &["target_url"]);
                    let ctx = s(&p, &["context"]);
                    let mark = if state == "success" { "passed" } else { state };
                    let text = if url.is_empty() {
                        format!("Check {ctx}: {mark}")
                    } else {
                        format!("Check [{ctx}]({url}): {mark}")
                    };
                    cx.note(&post, text)?;
                    match state {
                        "success" => cx.built(&post, &sha, "", true, ctx)?,
                        "failure" | "error" => cx.built(&post, &sha, "", false, ctx)?,
                        _ => {}
                    }
                }
            }
        }
        "check_run" => {
            let cr = &p["check_run"];
            if s(cr, &["status"]) == "completed" {
                let sha = s(cr, &["head_sha"]).to_string();
                if let Some(post) = cx.post_by_sha(&sha)? {
                    // A failing check turns the build red at once; green
                    // waits for the whole suite (check_suite).
                    if matches!(
                        s(cr, &["conclusion"]),
                        "failure" | "cancelled" | "timed_out" | "action_required"
                    ) {
                        let branch = s(cr, &["check_suite", "head_branch"]).to_string();
                        let name = s(cr, &["name"]).to_string();
                        cx.built(&post, &sha, &branch, false, &name)?;
                    }
                    cx.note(
                        &post,
                        format!(
                            "Check [{}]({}): {}",
                            s(cr, &["name"]),
                            s(cr, &["html_url"]),
                            s(cr, &["conclusion"])
                        ),
                    )?;
                }
            }
        }
        "check_suite" => {
            let cs = &p["check_suite"];
            if action == "completed" {
                let sha = s(cs, &["head_sha"]).to_string();
                if let Some(post) = cx.post_by_sha(&sha)? {
                    let branch = s(cs, &["head_branch"]).to_string();
                    match s(cs, &["conclusion"]) {
                        "success" => cx.built(&post, &sha, &branch, true, "all checks")?,
                        "failure" | "cancelled" | "timed_out" | "action_required" => {
                            cx.built(&post, &sha, &branch, false, "checks")?
                        }
                        _ => {}
                    }
                }
            }
        }
        "release" => {
            if action == "published" {
                let r = &p["release"];
                let tag = s(r, &["tag_name"]);
                let name = s(r, &["name"]);
                let key = format!("{repo}@{tag}");
                if cx.link("release", &key)?.is_none() {
                    let title = if name.is_empty() || name == tag {
                        format!("{repo} {tag}")
                    } else {
                        format!("{repo} {tag}: {name}")
                    };
                    let body = format!(
                        "[{tag}]({}) published by {sender}\n\n{}",
                        s(r, &["html_url"]),
                        s(r, &["body"])
                    );
                    cx.create("release", &key, PostType::Release, title, body, None)?;
                }
            }
        }
        "push" | "create" | "delete" | "fork" | "star" | "watch" | "repository" | "wiki" => {}
        other => bail!("unsupported event: {other}"),
    }
    Ok(Handled {
        applied: cx.applied,
        woke: cx.woke,
    })
}
