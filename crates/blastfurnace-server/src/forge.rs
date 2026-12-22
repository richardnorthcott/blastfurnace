// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forge webhooks: Gitea/Forgejo first, GitHub too (same payload shapes),
//! and GitLab (its own shapes; see `gitlab`). GitCafe's are in
//! `forge_gitcafe`.
//!
//! A pull request becomes a Change post; later events (new commits, CI,
//! reviews, merge) are system comments in that post's tree, so the
//! discussion and the code's history sit together. Issues become Request
//! posts and releases Release posts. The server's own agent account signs
//! these events, so they are as verifiable as anyone's.

use crate::db::Bot;
use anyhow::{bail, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    new_id, Card, CardAction, CardField, CommentKind, Event, Op, PostState, PostType,
};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub struct Delivery<'a> {
    pub event: &'a str,
    pub forge: &'a str,
    pub signature: Option<&'a str>,
    pub body: &'a [u8],
}

/// Check the HMAC-SHA256 signature (Gitea: hex in X-Gitea-Signature;
/// GitHub: `sha256=` hex in X-Hub-Signature-256), in constant time.
/// GitLab sends the secret itself in X-Gitlab-Token rather than a
/// signature; that is compared in constant time.
pub fn verify(secret: &str, d: &Delivery) -> Result<()> {
    // A GitCafe connection waiting for its secret.
    anyhow::ensure!(
        !secret.is_empty(),
        "forbidden: this connection has no secret yet"
    );
    let sig = d.signature.context("forbidden: unsigned webhook")?;
    if d.forge == "gitlab" {
        use subtle::ConstantTimeEq;
        let (a, b) = (
            Sha256::digest(sig.as_bytes()),
            Sha256::digest(secret.as_bytes()),
        );
        anyhow::ensure!(
            bool::from(a.ct_eq(&b)),
            "forbidden: webhook token does not match"
        );
        return Ok(());
    }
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

pub(crate) fn clip(t: &str, max: usize) -> String {
    if t.len() <= max {
        return t.to_string();
    }
    let mut end = max - 3;
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &t[..end])
}

/// The card on a pull request's or issue's post: what it is, and buttons
/// that act on it through forge write-back (`forge_action`).
pub(crate) fn forge_card(
    kind: &str,
    key: &str,
    url: &str,
    fields: Vec<(&str, String)>,
    open: bool,
) -> Card {
    let mut fields: Vec<CardField> = fields
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(l, v)| CardField {
            label: l.to_string(),
            value: clip(&v, 500),
        })
        .collect();
    if !url.is_empty() {
        fields.push(CardField {
            label: "Link".into(),
            value: clip(url, 500),
        });
    }
    let mut c = Card {
        kind: kind.into(),
        title: clip(key, 200),
        fields,
        actions: vec![],
    };
    set_open(&mut c, if open { "Open" } else { "Closed" }, open);
    c
}

/// Sets the card's State field and the buttons that fit it. The post id
/// goes into each button's params when the card is stored (see `stamp`).
pub(crate) fn set_open(c: &mut Card, state: &str, open: bool) {
    c.fields.retain(|f| f.label != "State");
    c.fields.insert(
        0,
        CardField {
            label: "State".into(),
            value: state.into(),
        },
    );
    let act = |id: &str, label: &str| CardAction {
        id: id.into(),
        label: label.into(),
        action: "forge_action".into(),
        params: serde_json::json!({ "do": id }),
    };
    // Settling a pull request: each asks the person first (card_action).
    let settle = |id: &str, label: &str, params: serde_json::Value| CardAction {
        id: id.into(),
        label: label.into(),
        action: "forge_action".into(),
        params,
    };
    // A stack card is the bottom pull request's own card with the stack
    // added (forge_stacks), so it keeps a pull request's buttons.
    c.actions = if open && matches!(c.kind.as_str(), "pull_request" | "stack") {
        vec![
            act("comment", "Comment"),
            settle(
                "approve",
                "Approve",
                serde_json::json!({ "do": "review", "event": "approve", "confirm": true }),
            ),
            settle(
                "request_changes",
                "Request changes",
                serde_json::json!({ "do": "review", "event": "request_changes", "confirm": true }),
            ),
            settle(
                "merge",
                "Merge",
                serde_json::json!({ "do": "merge", "confirm": true }),
            ),
            act("label", "Label"),
            act("close", "Close"),
        ]
    } else if open {
        vec![
            act("comment", "Comment"),
            act("label", "Label"),
            act("close", "Close"),
        ]
    } else {
        vec![act("comment", "Comment"), act("reopen", "Reopen")]
    };
}

/// Puts the post id into each forge_action button's params.
pub(crate) fn stamp(c: &mut Card, post: &str) {
    for a in &mut c.actions {
        if matches!(
            a.action.as_str(),
            "forge_action" | "basecamp_action" | "meeting_tasks" | "tool_action"
        ) {
            a.params["post"] = serde_json::json!(post);
        }
    }
}

pub(crate) struct Ctx<'a> {
    pub(crate) store: &'a mut Store,
    pub(crate) bot: &'a Bot,
    pub(crate) hook: &'a str,
    pub(crate) space: &'a str,
    pub(crate) applied: Vec<i64>,
    /// Reminders a build result made due.
    pub(crate) woke: usize,
}

impl Ctx<'_> {
    pub(crate) fn apply(&mut self, op: Op) -> Result<()> {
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

    pub(crate) fn link(&self, kind: &str, key: &str) -> Result<Option<String>> {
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

    /// Links the post to the jj change at `sha`, if known; returns
    /// " (change `…`)" for the note, or nothing.
    pub(crate) fn follow_change(&self, repo: &str, post: &str, sha: &str) -> Result<String> {
        let Some(c) = crate::changes::change_of(self.store, repo, sha)? else {
            return Ok(String::new());
        };
        crate::changes::link(self.store, post, repo, &c, &self.bot.account)?;
        Ok(format!(" (change `{}`)", &c[..c.len().min(12)]))
    }

    pub(crate) fn set_link(
        &self,
        kind: &str,
        key: &str,
        post: &str,
        sha: Option<&str>,
    ) -> Result<()> {
        self.store.conn().execute(
            "INSERT INTO srv_forge_links(hook, kind, key, post, sha) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(hook, kind, key) DO UPDATE SET post = excluded.post, sha = coalesce(excluded.sha, srv_forge_links.sha)",
            params![self.hook, kind, key, post, sha],
        )?;
        Ok(())
    }

    pub(crate) fn post_by_sha(&self, sha: &str) -> Result<Option<String>> {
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
    pub(crate) fn built(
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

    /// How our comments are marked: as system ones where we may, else as
    /// anyone's (@furnace is only a member of the space).
    pub(crate) fn comment_kind(&self) -> Result<CommentKind> {
        let role = self.store.role(self.space, &self.bot.account)?;
        Ok(match role.as_deref() {
            Some("member" | "reviewer" | "guest") => CommentKind::Comment,
            _ => CommentKind::System,
        })
    }

    pub(crate) fn note(&mut self, post: &str, body: String) -> Result<()> {
        let comment_kind = self.comment_kind()?;
        self.apply(Op::CommentCreate {
            comment: new_id("c"),
            post: post.to_string(),
            parent: None,
            body,
            comment_kind,
            anchor: None,
            card: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create(
        &mut self,
        kind: &str,
        key: &str,
        post_type: PostType,
        title: String,
        body: String,
        sha: Option<&str>,
        card: Option<Card>,
    ) -> Result<String> {
        let post = new_id("p");
        let card = card.map(|mut c| {
            stamp(&mut c, &post);
            c
        });
        self.apply(Op::PostCreate {
            post: post.clone(),
            title: clip(&title, 290),
            body: clip(&body, 60_000),
            post_type,
            no_bump: false,
            card,
        })?;
        self.set_link(kind, key, &post, sha)?;
        Ok(post)
    }

    /// The State on a post's card, if it has one.
    pub(crate) fn card_label(&self, post: &str) -> Result<Option<String>> {
        let raw: Option<String> = self
            .store
            .conn()
            .query_row("SELECT card FROM posts WHERE id = ?1", [post], |r| r.get(0))
            .optional()?
            .flatten();
        Ok(raw
            .and_then(|r| serde_json::from_str::<Card>(&r).ok())
            .and_then(|c| {
                c.fields
                    .into_iter()
                    .find(|f| f.label == "State")
                    .map(|f| f.value)
            }))
    }

    /// Updates the State on a post's card (if it has one) and its buttons.
    pub(crate) fn card_state(&mut self, post: &str, label: &str, open: bool) -> Result<()> {
        let raw: Option<String> = self
            .store
            .conn()
            .query_row("SELECT card FROM posts WHERE id = ?1", [post], |r| r.get(0))
            .optional()?
            .flatten();
        let Some(mut card) = raw.and_then(|r| serde_json::from_str::<Card>(&r).ok()) else {
            return Ok(());
        };
        set_open(&mut card, label, open);
        stamp(&mut card, post);
        self.apply(Op::PostEdit {
            post: post.to_string(),
            title: None,
            body: None,
            card: Some(card),
        })
    }

    pub(crate) fn state(&mut self, post: &str, state: PostState) -> Result<()> {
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

/// Turn one delivery into events, then bring the repository's stacks,
/// merge queue and swarms up to date with it (`forge_flow`).
pub fn handle(
    store: &mut Store,
    bot: &Bot,
    hook: &str,
    space: &str,
    d: &Delivery,
) -> Result<Handled> {
    let mut h = handle_delivery(store, bot, hook, space, d)?;
    let p: Value = serde_json::from_slice(d.body).context("webhook body is not JSON")?;
    let mut cx = Ctx {
        store,
        bot,
        hook,
        space,
        applied: Vec::new(),
        woke: 0,
    };
    crate::forge_flow::after_delivery(&mut cx, d.event, &p)?;
    h.applied.extend(cx.applied);
    Ok(h)
}

fn handle_delivery(
    store: &mut Store,
    bot: &Bot,
    hook: &str,
    space: &str,
    d: &Delivery,
) -> Result<Handled> {
    let p: Value = serde_json::from_slice(d.body).context("webhook body is not JSON")?;
    if d.forge == "gitlab" {
        let mut cx = Ctx {
            store,
            bot,
            hook,
            space,
            applied: Vec::new(),
            woke: 0,
        };
        gitlab(&mut cx, hook, d.event, &p)?;
        return Ok(Handled {
            applied: cx.applied,
            woke: cx.woke,
        });
    }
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
                    let card = forge_card(
                        "pull_request",
                        &key,
                        url,
                        vec![
                            ("Repository", repo.clone()),
                            ("Author", s(pr, &["user", "login"]).to_string()),
                            (
                                "Branch",
                                format!(
                                    "{} → {}",
                                    s(pr, &["head", "ref"]),
                                    s(pr, &["base", "ref"])
                                ),
                            ),
                        ],
                        true,
                    );
                    let post = cx.create(
                        "pr",
                        &key,
                        PostType::Change,
                        title.clone(),
                        body,
                        Some(&sha),
                        Some(card),
                    )?;
                    cx.follow_change(&repo, &post, &sha)?;
                    if let Some(m) = pr["mergeable"].as_bool() {
                        crate::forge_prs::set_mergeable(cx.store, &post, Some(m))?;
                    }
                    crate::forge_tasks::on_pr(
                        &mut cx,
                        &post,
                        &[s(pr, &["title"]), s(pr, &["body"]), s(pr, &["head", "ref"])],
                        crate::forge_tasks::Moment::Open,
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
            if let Some(m) = pr["mergeable"].as_bool() {
                crate::forge_prs::set_mergeable(cx.store, &post, Some(m))?;
            }
            if let Some(l) = crate::forge_prs::labels_of(pr) {
                crate::forge_prs::set_labels(cx.store, &post, &l)?;
            }
            // Tasks the pull request names move with it (`forge.tasks`).
            let moment = match action.as_str() {
                "closed" if pr["merged"].as_bool().unwrap_or(false) => {
                    Some(crate::forge_tasks::Moment::Merge)
                }
                "review_requested" => Some(crate::forge_tasks::Moment::Review),
                "opened" | "reopened" | "edited" | "synchronize" | "synchronized" => {
                    Some(crate::forge_tasks::Moment::Open)
                }
                _ => None,
            };
            if let Some(m) = moment {
                crate::forge_tasks::on_pr(
                    &mut cx,
                    &post,
                    &[s(pr, &["title"]), s(pr, &["body"]), s(pr, &["head", "ref"])],
                    m,
                )?;
            }
            match action.as_str() {
                "closed" if pr["merged"].as_bool().unwrap_or(false) => {
                    // Merged from Blastfurnace: the post already says so.
                    if cx.card_label(&post)?.as_deref() == Some("Merged") {
                        return Ok(Handled {
                            applied: cx.applied,
                            woke: cx.woke,
                        });
                    }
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
                    cx.card_state(&post, "Merged", false)?;
                }
                "closed" => {
                    cx.note(&post, format!("Closed without merging by {sender}"))?;
                    cx.state(&post, PostState::Resolved)?;
                    cx.card_state(&post, "Closed", false)?;
                }
                "reopened" => {
                    cx.note(&post, format!("Reopened by {sender}"))?;
                    cx.state(&post, PostState::Open)?;
                    cx.card_state(&post, "Open", true)?;
                }
                "synchronize" | "synchronized" => {
                    cx.set_link("pr", &key, &post, Some(&sha))?;
                    crate::forge_heat::seen(cx.store, &post, "push", &sender, &p["sender"])?;
                    crate::forge_prs::set_checks(cx.store, &post, None)?;
                    let change = cx.follow_change(&repo, &post, &sha)?;
                    cx.note(
                        &post,
                        format!(
                            "{sender} pushed new commits; head is now `{}`{change}",
                            &sha[..sha.len().min(10)]
                        ),
                    )?;
                }
                "edited" => cx.apply(Op::PostEdit {
                    post: post.clone(),
                    title: Some(clip(&title, 290)),
                    body: None,
                    card: None,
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
                let verdict = match state.as_str() {
                    "approved" => Some("approved"),
                    "requested changes" | "changes requested" | "request changes" => {
                        Some("changes_requested")
                    }
                    _ => None,
                };
                if verdict.is_some() && d.event != "pull_request_review_comment" {
                    crate::forge_prs::set_review(cx.store, &post, verdict)?;
                    crate::forge_tasks::on_pr(
                        &mut cx,
                        &post,
                        &[],
                        crate::forge_tasks::Moment::Review,
                    )?;
                }
                let kind = if d.event == "pull_request_review_comment" {
                    "review_comment"
                } else {
                    crate::forge_heat::review_kind(&state)
                };
                crate::forge_heat::seen(cx.store, &post, kind, &sender, &p["sender"])?;
                if d.event == "pull_request_review_comment" {
                    let c = &p["comment"];
                    let line = c["line"].as_i64().or(c["original_line"].as_i64());
                    let id = n(c, &["id"]).to_string();
                    crate::coderabbit::seen(
                        cx.store,
                        &post,
                        &sender,
                        s(c, &["body"]),
                        Some((&id, s(c, &["path"]), line)),
                    )?;
                } else {
                    crate::coderabbit::seen(
                        cx.store,
                        &post,
                        &sender,
                        s(&p, &["review", "body"]),
                        None,
                    )?;
                }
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
                    let card = forge_card(
                        "issue",
                        &key,
                        s(is, &["html_url"]),
                        vec![
                            ("Repository", repo.clone()),
                            ("Author", s(is, &["user", "login"]).to_string()),
                        ],
                        true,
                    );
                    cx.create(
                        "issue",
                        &key,
                        PostType::Request,
                        title,
                        body,
                        None,
                        Some(card),
                    )?;
                }
                (Some(post), "closed") => {
                    cx.note(&post, format!("Closed by {sender}"))?;
                    cx.state(&post, PostState::Resolved)?;
                    cx.card_state(&post, "Closed", false)?;
                }
                (Some(post), "reopened") => {
                    cx.note(&post, format!("Reopened by {sender}"))?;
                    cx.state(&post, PostState::Open)?;
                    cx.card_state(&post, "Open", true)?;
                }
                (Some(post), "edited") => cx.apply(Op::PostEdit {
                    post,
                    title: Some(clip(&title, 290)),
                    body: None,
                    card: None,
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
            let ours = crate::forge_write::sent_by_us(
                cx.store,
                hook,
                &n(&p, &["comment", "id"]).to_string(),
            )?;
            if action == "created" && !ours {
                if let Some(post) = cx.link(kind, &key)? {
                    if kind == "pr" {
                        crate::forge_heat::seen(cx.store, &post, "comment", &sender, &p["sender"])?;
                        crate::coderabbit::seen(
                            cx.store,
                            &post,
                            &sender,
                            s(&p, &["comment", "body"]),
                            None,
                        )?;
                    }
                    let bot = if crate::forge_heat::forge_bot(&sender, &p["sender"]) {
                        " (bot)"
                    } else {
                        ""
                    };
                    cx.note(
                        &post,
                        clip(
                            &format!(
                                "**{sender}**{bot} on {forge}:\n\n{}",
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
            if let Some(post) = cx.post_by_sha(&sha)? {
                let checks = match state {
                    "success" => "passed",
                    "pending" => "pending",
                    _ => "failed",
                };
                crate::forge_prs::set_checks(cx.store, &post, Some(checks))?;
            }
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
                        crate::forge_prs::set_checks(cx.store, &post, Some("failed"))?;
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
                        "success" => {
                            crate::forge_prs::set_checks(cx.store, &post, Some("passed"))?;
                            cx.built(&post, &sha, &branch, true, "all checks")?
                        }
                        "failure" | "cancelled" | "timed_out" | "action_required" => {
                            crate::forge_prs::set_checks(cx.store, &post, Some("failed"))?;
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
                let assets = r["assets"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                (
                                    s(x, &["name"]).to_string(),
                                    s(x, &["browser_download_url"]).to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                crate::forge_releases::publish(
                    &mut cx,
                    &crate::forge_releases::Release {
                        repo: repo.clone(),
                        tag: s(r, &["tag_name"]).to_string(),
                        name: s(r, &["name"]).to_string(),
                        notes: s(r, &["body"]).to_string(),
                        url: s(r, &["html_url"]).to_string(),
                        assets,
                        by: sender.clone(),
                        draft: false,
                    },
                )?;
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

/// The repository's path and web address in a delivery, whichever forge sent it.
pub fn repo_of(p: &Value) -> (Option<&str>, Option<&str>) {
    if p["project"].is_object() {
        (
            p["project"]["path_with_namespace"].as_str(),
            p["project"]["web_url"].as_str(),
        )
    } else {
        (
            p["repository"]["full_name"].as_str(),
            p["repository"]["html_url"].as_str(),
        )
    }
}

/// GitLab: merge requests (`group/project!12`) become Change posts, issues
/// (`group/project#3`) Request posts, releases Release posts; pipelines and
/// comments land in the post's tree as on the other forges.
fn gitlab(cx: &mut Ctx, hook: &str, event: &str, p: &Value) -> Result<()> {
    let repo = s(p, &["project", "path_with_namespace"]).to_string();
    let sender = s(p, &["user", "username"]).to_string();
    let o = &p["object_attributes"];
    // Release deliveries carry their fields at the top level.
    let action = if o.is_object() {
        s(o, &["action"])
    } else {
        s(p, &["action"])
    };
    match event {
        "Merge Request Hook" => {
            let key = format!("{repo}!{}", n(o, &["iid"]));
            let sha = s(o, &["last_commit", "id"]).to_string();
            let url = s(o, &["url"]);
            let title = format!("{key}: {}", s(o, &["title"]));
            let post = match cx.link("pr", &key)? {
                Some(post) => post,
                None => {
                    let body = format!(
                        "**{sender}** opened [{key}]({url}) on GitLab · `{}` → `{}`\n\n{}",
                        s(o, &["source_branch"]),
                        s(o, &["target_branch"]),
                        s(o, &["description"])
                    );
                    let card = forge_card(
                        "pull_request",
                        &key,
                        url,
                        vec![
                            ("Repository", repo.clone()),
                            ("Author", sender.clone()),
                            (
                                "Branch",
                                format!(
                                    "{} → {}",
                                    s(o, &["source_branch"]),
                                    s(o, &["target_branch"])
                                ),
                            ),
                        ],
                        true,
                    );
                    let post = cx.create(
                        "pr",
                        &key,
                        PostType::Change,
                        title.clone(),
                        body,
                        Some(&sha),
                        Some(card),
                    )?;
                    cx.follow_change(&repo, &post, &sha)?;
                    crate::forge_tasks::on_pr(
                        cx,
                        &post,
                        &[
                            s(o, &["title"]),
                            s(o, &["description"]),
                            s(o, &["source_branch"]),
                        ],
                        crate::forge_tasks::Moment::Open,
                    )?;
                    if action == "open" {
                        return Ok(());
                    }
                    post
                }
            };
            let status = o["detailed_merge_status"]
                .as_str()
                .or(o["merge_status"].as_str())
                .unwrap_or("");
            if let Some(m) = crate::forge_prs::gitlab_mergeable(status) {
                crate::forge_prs::set_mergeable(cx.store, &post, Some(m))?;
            }
            // GitLab puts the labels beside the merge request.
            if let Some(l) = crate::forge_prs::labels_of(p) {
                crate::forge_prs::set_labels(cx.store, &post, &l)?;
            }
            let moment = match action {
                "merge" => Some(crate::forge_tasks::Moment::Merge),
                "approved" | "approval" | "unapproved" => Some(crate::forge_tasks::Moment::Review),
                "open" | "reopen" | "update" => Some(crate::forge_tasks::Moment::Open),
                _ => None,
            };
            if let Some(m) = moment {
                crate::forge_tasks::on_pr(
                    cx,
                    &post,
                    &[
                        s(o, &["title"]),
                        s(o, &["description"]),
                        s(o, &["source_branch"]),
                    ],
                    m,
                )?;
            }
            match action {
                "merge" if cx.card_label(&post)?.as_deref() == Some("Merged") => {}
                "merge" => {
                    cx.note(
                        &post,
                        format!("Merged into `{}` by {sender}", s(o, &["target_branch"])),
                    )?;
                    cx.state(&post, PostState::Resolved)?;
                    cx.card_state(&post, "Merged", false)?;
                }
                "close" => {
                    cx.note(&post, format!("Closed without merging by {sender}"))?;
                    cx.state(&post, PostState::Resolved)?;
                    cx.card_state(&post, "Closed", false)?;
                }
                "reopen" => {
                    cx.note(&post, format!("Reopened by {sender}"))?;
                    cx.state(&post, PostState::Open)?;
                    cx.card_state(&post, "Open", true)?;
                }
                "update" if !sha.is_empty() && p["object_attributes"]["oldrev"].is_string() => {
                    cx.set_link("pr", &key, &post, Some(&sha))?;
                    crate::forge_heat::seen(cx.store, &post, "push", &sender, &p["user"])?;
                    crate::forge_prs::set_checks(cx.store, &post, None)?;
                    let change = cx.follow_change(&repo, &post, &sha)?;
                    cx.note(
                        &post,
                        format!(
                            "{sender} pushed new commits; head is now `{}`{change}",
                            &sha[..sha.len().min(10)]
                        ),
                    )?;
                }
                "update" if p["changes"]["title"].is_object() => cx.apply(Op::PostEdit {
                    post: post.clone(),
                    title: Some(clip(&title, 290)),
                    body: None,
                    card: None,
                })?,
                "approved" => {
                    crate::forge_prs::set_review(cx.store, &post, Some("approved"))?;
                    crate::forge_heat::seen(cx.store, &post, "approve", &sender, &p["user"])?;
                    cx.note(&post, format!("{sender} approved"))?
                }
                "unapproved" => {
                    crate::forge_prs::set_review(cx.store, &post, None)?;
                    cx.note(&post, format!("{sender} withdrew approval"))?
                }
                _ => {}
            }
        }
        "Issue Hook" | "Confidential Issue Hook" => {
            let key = format!("{repo}#{}", n(o, &["iid"]));
            let title = format!("{key}: {}", s(o, &["title"]));
            match (cx.link("issue", &key)?, action) {
                (None, _) => {
                    let url = s(o, &["url"]);
                    let body = format!(
                        "**{sender}** opened [{key}]({url}) on GitLab\n\n{}",
                        s(o, &["description"])
                    );
                    let card = forge_card(
                        "issue",
                        &key,
                        url,
                        vec![("Repository", repo.clone()), ("Author", sender.clone())],
                        true,
                    );
                    cx.create(
                        "issue",
                        &key,
                        PostType::Request,
                        title,
                        body,
                        None,
                        Some(card),
                    )?;
                }
                (Some(post), "close") => {
                    cx.note(&post, format!("Closed by {sender}"))?;
                    cx.state(&post, PostState::Resolved)?;
                    cx.card_state(&post, "Closed", false)?;
                }
                (Some(post), "reopen") => {
                    cx.note(&post, format!("Reopened by {sender}"))?;
                    cx.state(&post, PostState::Open)?;
                    cx.card_state(&post, "Open", true)?;
                }
                (Some(post), "update") if p["changes"]["title"].is_object() => {
                    cx.apply(Op::PostEdit {
                        post,
                        title: Some(clip(&title, 290)),
                        body: None,
                        card: None,
                    })?
                }
                _ => {}
            }
        }
        "Note Hook" | "Confidential Note Hook" => {
            let (kind, key) = match s(o, &["noteable_type"]) {
                "MergeRequest" => ("pr", format!("{repo}!{}", n(p, &["merge_request", "iid"]))),
                "Issue" => ("issue", format!("{repo}#{}", n(p, &["issue", "iid"]))),
                _ => return Ok(()),
            };
            let ours = crate::forge_write::sent_by_us(cx.store, hook, &n(o, &["id"]).to_string())?;
            if !ours && !o["system"].as_bool().unwrap_or(false) {
                if let Some(post) = cx.link(kind, &key)? {
                    if kind == "pr" {
                        crate::forge_heat::seen(cx.store, &post, "comment", &sender, &p["user"])?;
                        let pos = &o["position"];
                        let id = n(o, &["id"]).to_string();
                        let inline = pos["new_path"].as_str().map(|f| {
                            (
                                id.as_str(),
                                f,
                                pos["new_line"].as_i64().or(pos["old_line"].as_i64()),
                            )
                        });
                        crate::coderabbit::seen(cx.store, &post, &sender, s(o, &["note"]), inline)?;
                    }
                    cx.note(
                        &post,
                        clip(
                            &format!("**{sender}** on GitLab:\n\n{}", s(o, &["note"])),
                            60_000,
                        ),
                    )?;
                }
            }
        }
        "Pipeline Hook" => {
            let sha = s(o, &["sha"]).to_string();
            let status = s(o, &["status"]);
            let post = match cx.post_by_sha(&sha)? {
                Some(post) => Some(post),
                None => match p["merge_request"]["iid"].as_i64() {
                    Some(iid) => cx.link("pr", &format!("{repo}!{iid}"))?,
                    None => None,
                },
            };
            if let (Some(post), true) = (
                &post,
                matches!(
                    status,
                    "pending" | "running" | "created" | "waiting_for_resource"
                ),
            ) {
                crate::forge_prs::set_checks(cx.store, post, Some("pending"))?;
            }
            if let (Some(post), true) = (post, matches!(status, "success" | "failed" | "canceled"))
            {
                crate::forge_prs::set_checks(
                    cx.store,
                    &post,
                    Some(if status == "success" {
                        "passed"
                    } else {
                        "failed"
                    }),
                )?;
                let id = n(o, &["id"]);
                let url = format!("{}/-/pipelines/{id}", s(p, &["project", "web_url"]));
                let mark = if status == "success" {
                    "passed"
                } else {
                    status
                };
                cx.note(&post, format!("Pipeline [#{id}]({url}): {mark}"))?;
                let branch = s(o, &["ref"]).to_string();
                cx.built(
                    &post,
                    &sha,
                    &branch,
                    status == "success",
                    &format!("pipeline #{id}"),
                )?;
            }
        }
        "Release Hook" => {
            if action == "create" {
                let assets = p["assets"]["links"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| (s(x, &["name"]).to_string(), s(x, &["url"]).to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                crate::forge_releases::publish(
                    cx,
                    &crate::forge_releases::Release {
                        repo: repo.clone(),
                        tag: s(p, &["tag"]).to_string(),
                        name: s(p, &["name"]).to_string(),
                        notes: s(p, &["description"]).to_string(),
                        url: s(p, &["url"]).to_string(),
                        assets,
                        by: sender.clone(),
                        draft: false,
                    },
                )?;
            }
        }
        "Push Hook"
        | "Tag Push Hook"
        | "Job Hook"
        | "Wiki Page Hook"
        | "Deployment Hook"
        | "Feature Flag Hook"
        | "Emoji Hook"
        | "Member Hook"
        | "Resource Access Token Hook" => {}
        other => bail!("unsupported event: {other}"),
    }
    Ok(())
}
