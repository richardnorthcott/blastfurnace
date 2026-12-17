// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Client actions for roles and permissions, moderation and auto-mod,
//! custom emoji, polls and community events (features `roles`,
//! `moderation`, `automod`, `emoji`, `polls`, `events.rsvp`).
//!
//! `permissions` and `can` answer from this device's own copy of the
//! space, worked out by the same engine the host runs, so an app can grey
//! out what the person can't do without asking the server. The actions
//! are listed, with the others, in `actions::ACTIONS`.

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_proto::perms::{ModAction, PollResults};
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, Op, PostType};
use serde_json::{json, Value};
use std::time::Duration;

fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|x| !x.is_empty())
        .ok_or_else(|| anyhow!("{k} is required"))
}

fn os(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().map(str::to_string)
}

fn strings(v: &Value, k: &str) -> Vec<String> {
    v[k].as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn pct(t: &str) -> String {
    crate::actions::pct_pub(t)
}

fn me(c: &Client) -> Result<String> {
    Ok(c.require_session()?.account)
}

fn moderate(
    c: &Client,
    r: &Value,
    action: ModAction,
    account: Option<String>,
    until: Option<i64>,
    seconds: Option<u32>,
) -> Result<Value> {
    c.submit_now(
        s(r, "space")?,
        Op::Moderate {
            action,
            account,
            until,
            seconds,
            reason: os(r, "reason").filter(|x| !x.trim().is_empty()),
            delete_hours: r["delete_hours"].as_u64().map(|h| h as u32),
        },
    )
}

/// The poll's local row: (space, post, anonymous, question, options).
fn poll_row(c: &Client, poll: &str) -> Result<(String, String, bool, String, Vec<String>)> {
    c.with_store(|st| {
        st.conn()
            .query_row(
                "SELECT space, post, anonymous, question, options FROM polls WHERE id = ?1",
                [poll],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    ))
                },
            )
            .map_err(|_| anyhow!("not found: that poll isn't on this device yet"))
    })
}

fn results_card(question: &str, v: &Value) -> Card {
    let options: Vec<String> = v["options"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let tally: Vec<i64> = v["tally"]
        .as_array()
        .map(|a| a.iter().map(|x| x.as_i64().unwrap_or(0)).collect())
        .unwrap_or_default();
    let voters = v["voters"].as_i64().unwrap_or(0);
    let mut fields: Vec<CardField> = options
        .iter()
        .enumerate()
        .take(19)
        .map(|(i, o)| {
            let n = tally.get(i).copied().unwrap_or(0);
            let pc = if voters > 0 { n * 100 / voters } else { 0 };
            CardField {
                label: blastfurnace_proto::text::preview(o, 60),
                value: format!("{n} ({pc}%)"),
            }
        })
        .collect();
    fields.push(CardField {
        label: "Voters".into(),
        value: voters.to_string(),
    });
    Card {
        kind: "poll_results".into(),
        title: blastfurnace_proto::text::preview(question, 200),
        fields,
        actions: vec![],
    }
}

/// Answers the actions listed under "Roles, moderation" in `ACTIONS`.
pub(crate) fn run(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let t = Duration::from_secs(30);
    match action {
        "roles" => {
            let sess = c.require_session()?;
            c.get(
                &sess,
                &format!("/v1/spaces/{}/roles", pct(s(r, "space")?)),
                t,
            )
        }
        "permissions" => {
            let space = s(r, "space")?;
            let who = match os(r, "handle") {
                Some(h) => c.account_id(&h)?,
                None => me(c)?,
            };
            c.with_store(|st| {
                st.permissions(&who, space)?
                    .ok_or_else(|| anyhow!("not found: not a member of that space"))
            })
        }
        "can" => {
            let space = s(r, "space")?;
            let perm = s(r, "permission")?;
            let who = match os(r, "handle") {
                Some(h) => c.account_id(&h)?,
                None => me(c)?,
            };
            c.with_store(|st| Ok(json!({ "can": st.can(&who, space, perm)?, "permission": perm })))
        }
        "role_set" => {
            let role = s(r, "role")?.to_string();
            c.submit_now(
                s(r, "space")?,
                Op::RoleSet {
                    name: if blastfurnace_proto::perms::builtin(&role).is_some() {
                        String::new()
                    } else {
                        os(r, "name").unwrap_or_else(|| role.clone())
                    },
                    role,
                    color: os(r, "color"),
                    position: r["position"].as_u64().map(|p| p as u32),
                    mentionable: r["mentionable"].as_bool().unwrap_or(false),
                    allow: strings(r, "allow"),
                    deny: strings(r, "deny"),
                    removed: r["removed"].as_bool().unwrap_or(false),
                },
            )
        }
        "role_assign" => c.submit_now(
            s(r, "space")?,
            Op::RoleAssign {
                account: c.account_id(s(r, "handle")?)?,
                role: s(r, "role")?.into(),
                on: r["on"].as_bool().unwrap_or(true),
            },
        ),
        "timeout" => {
            let minutes = r["minutes"].as_f64().context("minutes is required")?;
            let until = now_ms() + (minutes * 60_000.0) as i64;
            let who = c.account_id(s(r, "handle")?)?;
            moderate(c, r, ModAction::Timeout, Some(who), Some(until), None)
        }
        "untimeout" | "unban" | "warn" => {
            let who = c.account_id(s(r, "handle")?)?;
            let a = match action {
                "untimeout" => ModAction::Untimeout,
                "unban" => ModAction::Unban,
                _ => ModAction::Warn,
            };
            moderate(c, r, a, Some(who), None, None)
        }
        "slow_mode" => {
            let secs = r["seconds"].as_u64().context("seconds is required")? as u32;
            moderate(c, r, ModAction::SlowMode, None, None, Some(secs))
        }
        "kick" | "ban" => {
            let space = s(r, "space")?;
            let who = c.account_id(s(r, "handle")?)?;
            let a = if action == "kick" {
                ModAction::Kick
            } else {
                ModAction::Ban
            };
            let mut out = moderate(c, r, a, Some(who.clone()), None, None)?;
            // A ban takes their recent words with it, by deletes the banner signs.
            let mut deleted = 0;
            if let (ModAction::Ban, Some(h)) = (a, r["delete_hours"].as_u64()) {
                let since = now_ms() - (h.min(168) as i64) * 3_600_000;
                let targets: Vec<String> = c.with_store(|st| {
                    let mut q = st.conn().prepare(
                        "SELECT id FROM posts WHERE space = ?1 AND author = ?2 AND created_at >= ?3 AND deleted = 0
                         UNION ALL
                         SELECT c.id FROM comments c JOIN posts p ON p.id = c.post
                         WHERE p.space = ?1 AND c.author = ?2 AND c.created_at >= ?3 AND c.deleted = 0 AND p.deleted = 0",
                    )?;
                    let v = q
                        .query_map(rusqlite::params![space, who, since], |x| x.get(0))?
                        .collect::<Result<_, _>>()?;
                    Ok(v)
                })?;
                for tgt in targets {
                    if c.submit_now(space, Op::Delete { target: tgt }).is_ok() {
                        deleted += 1;
                    }
                }
            }
            let member = c.with_store(|st| Ok(st.role(space, &who)?.is_some()))?;
            if member {
                c.submit_now(space, Op::MemberRemove { account: who })?;
            }
            out["removed"] = json!(member);
            out["deleted"] = json!(deleted);
            Ok(out)
        }
        "mod_log" => {
            let sess = c.require_session()?;
            let limit = r["limit"].as_i64().unwrap_or(100);
            c.get(
                &sess,
                &format!("/v1/spaces/{}/modlog?limit={limit}", pct(s(r, "space")?)),
                t,
            )
        }
        "automod" => {
            let sess = c.require_session()?;
            c.get(
                &sess,
                &format!("/v1/spaces/{}/automod", pct(s(r, "space")?)),
                t,
            )
        }
        "set_automod" => {
            let sess = c.require_session()?;
            c.put(
                &sess,
                &format!("/v1/spaces/{}/automod", pct(s(r, "space")?)),
                &r["config"],
            )
        }
        "automod_held" => {
            let sess = c.require_session()?;
            c.get(
                &sess,
                &format!("/v1/spaces/{}/automod/held", pct(s(r, "space")?)),
                t,
            )
        }
        "automod_review" => {
            let sess = c.require_session()?;
            let out = c.post(
                &sess,
                &format!("/v1/automod/held/{}", pct(s(r, "hold")?)),
                &json!({ "decision": s(r, "decision")? }),
            )?;
            let _ = c.sync_if_idle();
            Ok(out)
        }
        "emoji" => {
            let sess = c.require_session()?;
            match os(r, "space") {
                Some(sp) => c.get(&sess, &format!("/v1/spaces/{}/emoji", pct(&sp)), t),
                None => c.get(&sess, "/v1/emoji", t),
            }
        }
        "emoji_add" | "emoji_remove" => {
            let removed = action == "emoji_remove";
            let file = if removed {
                None
            } else {
                let sess = c.require_session()?;
                let f = r
                    .get("file")
                    .filter(|v| !v.is_null())
                    .context("file is required")?;
                Some(c.file_ref(&sess, f)?)
            };
            let name = s(r, "name")?.trim_matches(':').to_string();
            let mut out = c.submit_now(
                s(r, "space")?,
                Op::EmojiSet {
                    name: name.clone(),
                    file,
                    sticker: r["sticker"].as_bool().unwrap_or(false),
                    removed,
                },
            )?;
            out["code"] = json!(format!(":{name}:"));
            Ok(out)
        }
        "server_emoji_add" => {
            let sess = c.require_session()?;
            let removed = r["removed"].as_bool().unwrap_or(false);
            let file = if removed {
                Value::Null
            } else {
                json!(c.file_ref(
                    &sess,
                    r.get("file")
                        .filter(|v| !v.is_null())
                        .context("file is required")?
                )?)
            };
            c.post(
                &sess,
                "/v1/emoji",
                &json!({"name": s(r, "name")?.trim_matches(':'), "file": file,
                        "sticker": r["sticker"].as_bool().unwrap_or(false), "removed": removed}),
            )
        }
        "poll_create" => {
            let space = s(r, "space")?.to_string();
            let question = s(r, "question")?.trim().to_string();
            let options = strings(r, "options");
            let poll = new_id("q");
            let post = match os(r, "post") {
                Some(p) => p,
                None => {
                    let post = new_id("p");
                    let fields = options
                        .iter()
                        .enumerate()
                        .take(20)
                        .map(|(i, o)| CardField {
                            label: format!("{}", i + 1),
                            value: o.clone(),
                        })
                        .collect();
                    let actions = options
                        .iter()
                        .enumerate()
                        .take(8)
                        .map(|(i, o)| CardAction {
                            id: format!("vote-{i}"),
                            label: blastfurnace_proto::text::preview(o, 60),
                            action: "poll_vote".into(),
                            params: json!({ "poll": poll, "choice": i }),
                        })
                        .collect();
                    c.submit_now(
                        &space,
                        Op::PostCreate {
                            post: post.clone(),
                            title: question.clone(),
                            body: r["body"].as_str().unwrap_or("").to_string(),
                            post_type: PostType::Question,
                            no_bump: false,
                            card: Some(Card {
                                kind: "poll".into(),
                                title: blastfurnace_proto::text::preview(&question, 200),
                                fields,
                                actions,
                            }),
                        },
                    )?;
                    post
                }
            };
            let closes_at = r["closes_at"].as_i64().or_else(|| {
                r["closes_in_minutes"]
                    .as_f64()
                    .map(|m| now_ms() + (m * 60_000.0) as i64)
            });
            let results: PollResults = match r.get("results").filter(|v| !v.is_null()) {
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|_| anyhow!("results is always, after_vote or after_close"))?,
                None => PollResults::Always,
            };
            let mut out = c.submit_now(
                &space,
                Op::PollSet {
                    poll: poll.clone(),
                    post: post.clone(),
                    question,
                    options,
                    multi: r["multi"].as_bool().unwrap_or(false),
                    anonymous: r["anonymous"].as_bool().unwrap_or(false),
                    closes_at,
                    results,
                    closed: false,
                },
            )?;
            out["poll"] = json!(poll);
            out["post"] = json!(post);
            Ok(out)
        }
        "poll_vote" => {
            let poll = s(r, "poll")?;
            let choices: Vec<u8> = match r.get("choices").and_then(Value::as_array) {
                Some(a) => a
                    .iter()
                    .filter_map(|x| x.as_u64().map(|n| n as u8))
                    .collect(),
                None => r["choice"]
                    .as_u64()
                    .map(|n| vec![n as u8])
                    .unwrap_or_default(),
            };
            let (space, _, anonymous, _, _) = poll_row(c, poll)?;
            if anonymous {
                let sess = c.require_session()?;
                c.post(
                    &sess,
                    &format!("/v1/polls/{}/vote", pct(poll)),
                    &json!({ "choices": choices }),
                )
            } else {
                c.submit_now(
                    &space,
                    Op::PollVote {
                        poll: poll.into(),
                        choices,
                    },
                )
            }
        }
        "poll" => {
            let sess = c.require_session()?;
            c.get(&sess, &format!("/v1/polls/{}", pct(s(r, "poll")?)), t)
        }
        "poll_close" => {
            let poll = s(r, "poll")?;
            let (space, post, _, question, _) = poll_row(c, poll)?;
            let viewer = me(c)?;
            let p = c
                .with_store(|st| st.poll(&viewer, poll))?
                .context("not found")?;
            c.submit_now(
                &space,
                Op::PollSet {
                    poll: poll.into(),
                    post: post.clone(),
                    question: p.question.clone(),
                    options: p.options.clone(),
                    multi: p.multi,
                    anonymous: p.anonymous,
                    closes_at: p.closes_at,
                    results: p.results,
                    closed: true,
                },
            )?;
            let sess = c.require_session()?;
            let res = c.get(&sess, &format!("/v1/polls/{}", pct(poll)), t)?;
            let comment = new_id("c");
            c.submit_now(
                &space,
                Op::CommentCreate {
                    comment: comment.clone(),
                    post,
                    parent: None,
                    body: "The poll has closed.".into(),
                    comment_kind: blastfurnace_proto::CommentKind::Comment,
                    anchor: None,
                    card: Some(results_card(&question, &res)),
                },
            )?;
            Ok(json!({ "poll": poll, "closed": true, "comment": comment, "results": res }))
        }
        "events" => {
            let sess = c.require_session()?;
            match os(r, "space") {
                Some(sp) => c.get(
                    &sess,
                    &format!("/v1/calendar/community?space={}", pct(&sp)),
                    t,
                ),
                None => c.get(&sess, "/v1/calendar/community", t),
            }
        }
        "event" => {
            let sess = c.require_session()?;
            c.get(
                &sess,
                &format!("/v1/calendar/community/{}", pct(s(r, "id")?)),
                t,
            )
        }
        "event_create" => {
            let sess = c.require_session()?;
            let mut body = r.clone();
            if let Some(o) = body.as_object_mut() {
                o.remove("action");
                o.remove("announce");
            }
            let mut ev = c.post(&sess, "/v1/calendar/community", &body)?;
            if r["announce"].as_bool().unwrap_or(false) {
                let id = ev["id"].as_str().unwrap_or_default().to_string();
                let card: Card = serde_json::from_value(ev["card"].clone())?;
                let post = new_id("p");
                c.submit_now(
                    s(r, "space")?,
                    Op::PostCreate {
                        post: post.clone(),
                        title: s(r, "title")?.to_string(),
                        body: r["notes"].as_str().unwrap_or("").to_string(),
                        post_type: PostType::Announcement,
                        no_bump: false,
                        card: Some(card),
                    },
                )?;
                ev = c.put(
                    &sess,
                    &format!("/v1/calendar/community/{}", pct(&id)),
                    &json!({ "post": post }),
                )?;
            }
            Ok(ev)
        }
        "event_rsvp" => {
            let sess = c.require_session()?;
            c.post(
                &sess,
                &format!("/v1/calendar/community/{}/rsvp", pct(s(r, "event")?)),
                &json!({ "status": s(r, "status")? }),
            )
        }
        _ => bail!("unknown action {action}"),
    }
}
