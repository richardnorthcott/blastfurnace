// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Messages that go out later (feature `scheduled`) or again and again
//! (`scheduled.repeat`).
//!
//! This device signs them now and the server sends them, so no app needs to
//! be open then. In an end-to-end encrypted space the server can't hold
//! them: a message sent once waits on this device (`everyday::hold`), and a
//! repeating one is refused.
//!
//! A repeating message is signed ahead ([`HORIZON`], [`MAX_AHEAD`]).
//! [`top_up`], part of a sync, signs more for every series of yours the
//! server names, after checking that one of your own devices signed that
//! very series.

use crate::{Client, Session};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::fillin::{Fill, WORDS};
use blastfurnace_proto::repeat::Repeat;
use blastfurnace_proto::series::{Message, Series, HORIZON, MAX_AHEAD};
use blastfurnace_proto::{new_id, now_ms, CommentKind, Event, Op, PublicDeviceKey, Signed};
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(60);
const REPEAT: &str = "scheduled.repeat";
/// When this device last looked for series to sign more of (meta).
const LOOKED: &str = "series_looked";
/// How often it looks (ms).
const LOOK_EVERY: i64 = 6 * 3_600_000;
/// Further ahead than this, the author says whether a message goes out even
/// if they can't be reached (ms): the server's `QUIET_LIMIT`.
const ASK_AFTER: i64 = 90 * 86_400_000;
/// What one request may weigh; the server takes 8 MB, and keeps 4 MB for a
/// series.
const MAX_BYTES: usize = 3 * 1024 * 1024;

fn st<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str().with_context(|| format!("invalid: give {k}"))
}

fn enc(s: &str) -> String {
    crate::actions::pct_pub(s)
}

/// The time an action gives: `at` or `in_minutes`.
pub(crate) fn when_of(r: &Value) -> Result<i64> {
    if let Some(m) = r["in_minutes"].as_f64() {
        return Ok(now_ms() + (m * 60_000.0) as i64);
    }
    match &r["at"] {
        Value::Number(n) => n.as_i64().context("invalid: at is ms since 1970"),
        Value::String(s) => blastfurnace_proto::time::parse_rfc3339(s)
            .map(Ok)
            .unwrap_or_else(|| s.trim().parse::<i64>())
            .map_err(|_| anyhow!("invalid: at is ms since 1970 or an RFC 3339 time")),
        _ => bail!("invalid: give at (a time) or in_minutes"),
    }
}

pub(crate) fn timed(r: &Value) -> bool {
    !r["at"].is_null() || !r["in_minutes"].is_null()
}

/// The rule in `repeat`. Left out, its time zone is this device's and its
/// first day is today there.
pub(crate) fn repeat_of(r: &Value) -> Result<Option<Repeat>> {
    let mut v = r["repeat"].clone();
    if v.is_null() {
        return Ok(None);
    }
    let o = v
        .as_object_mut()
        .context("invalid: repeat is a rule: {every, time, …}")?;
    if o.get("time_zone").is_none_or(Value::is_null) {
        let zone = blastfurnace_proto::time::local_zone()
            .context("invalid: say which time_zone, an IANA name such as Asia/Tokyo")?;
        o.insert("time_zone".into(), json!(zone));
    }
    if o.get("from").is_none_or(Value::is_null) {
        let zone = o["time_zone"].as_str().unwrap_or_default().to_string();
        let today = blastfurnace_proto::time::day_in(now_ms(), &zone)
            .context("invalid: time_zone is an IANA name such as Asia/Tokyo")?;
        o.insert("from".into(), json!(today));
    }
    o.retain(|_, x| !x.is_null());
    let rule: Repeat = serde_json::from_value(v).map_err(|e| anyhow!("invalid: repeat: {e}"))?;
    rule.check()?;
    Ok(Some(rule))
}

/// The space and the message an action asks for.
fn message_of(c: &Client, r: &Value) -> Result<(String, Message)> {
    match (r["post"].as_str(), r["space"].as_str()) {
        (Some(post), _) => Ok((
            c.space_of_target(post)?,
            Message::Comment {
                post: post.into(),
                parent: r["parent"].as_str().map(str::to_string),
                body: st(r, "body")?.to_string(),
            },
        )),
        (None, Some(space)) => Ok((
            space.to_string(),
            Message::Post {
                title: st(r, "title")?.trim().to_string(),
                body: r["body"].as_str().unwrap_or("").to_string(),
                post_type: match &r["type"] {
                    Value::Null => Default::default(),
                    t => serde_json::from_value(t.clone()).map_err(|_| anyhow!("bad type: {t}"))?,
                },
                card: crate::actions::card_of(r)?,
            },
        )),
        _ => bail!(
            "invalid: give a space (and title) for a post, or a post (and body) for a comment"
        ),
    }
}

/// The message with the words that `r` gives in place of its own.
fn reworded(m: Message, r: &Value) -> Message {
    let new = |k: &str, old: String| r[k].as_str().map_or(old, str::to_string);
    match m {
        Message::Post {
            title,
            body,
            post_type,
            card,
        } => Message::Post {
            title: new("title", title).trim().to_string(),
            body: new("body", body),
            post_type,
            card,
        },
        Message::Comment { post, parent, body } => Message::Comment {
            post,
            parent,
            body: new("body", body),
        },
    }
}

/// The message in an op, to change it.
pub(crate) fn message_in(op: Op) -> Result<Message> {
    Ok(match op {
        Op::PostCreate {
            title,
            body,
            post_type,
            card,
            ..
        } => Message::Post {
            title,
            body,
            post_type,
            card,
        },
        Op::CommentCreate {
            post,
            parent,
            body,
            comment_kind: CommentKind::Comment,
            ..
        } => Message::Comment { post, parent, body },
        _ => bail!("invalid: that message can't be changed; cancel it and write a new one"),
    })
}

fn fresh_op(m: &Message) -> Op {
    m.op(new_id(match m {
        Message::Post { .. } => "p",
        Message::Comment { .. } => "c",
    }))
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "schedule" => {
            let at = when_of(r)?;
            let (space, m) = message_of(c, r)?;
            let op = fresh_op(&m);
            // An encrypted space's server can't hold it; this device does.
            if c.seal_needed(&space)? {
                return crate::everyday::hold(c, &space, op, at);
            }
            let ev = c.sign_at(&space, op, at)?;
            let mut b = json!({"event": ev});
            if let Some(v) = unreachable_of(r, at)? {
                b["even_if_unreachable"] = json!(v);
            }
            c.post(&sess, "/v1/scheduled", &b)
        }
        "schedule_repeat" => {
            let rule =
                repeat_of(r)?.context("invalid: say how it repeats: repeat {every, time}")?;
            let (space, m) = message_of(c, r)?;
            start(c, &sess, new_id("sr"), space, m, rule, fill_of(r)?, None)
        }
        "schedule_preview" => preview(r),
        "schedule_pause" => {
            let id = st(r, "id")?;
            let paused = r["paused"].as_bool().unwrap_or(true);
            let v = c.put(
                &sess,
                &format!("/v1/scheduled/series/{}/paused", enc(id)),
                &json!({"paused": paused}),
            )?;
            if !paused {
                sign_wanted(c, &sess, &v);
            }
            Ok(shown(v))
        }
        "schedule_space" => c.get(
            &sess,
            &format!("/v1/scheduled/spaces/{}", enc(st(r, "space")?)),
            T,
        ),
        "schedule_take_over" => {
            let (id, space) = (st(r, "id")?, st(r, "space")?);
            let all = c.get(&sess, &format!("/v1/scheduled/spaces/{}", enc(space)), T)?;
            let old = all
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| x["id"] == id)
                .context("not found: no such repeating message")?;
            ensure!(
                old["words_hidden"] != true,
                "forbidden: its words are its author's alone until it has gone out once"
            );
            // Your own message from here on, with the same words and times
            // unless you give others.
            let (_, m) = message_of(c, &as_request(old, space))?;
            let rule = match repeat_of(r)? {
                Some(rule) => rule,
                None => serde_json::from_value(old["repeat"].clone())?,
            };
            let fill = match fill_of(r)? {
                Some(f) => Some(f),
                None => serde_json::from_value(old["fill"].clone())?,
            };
            start(
                c,
                &sess,
                new_id("sr"),
                space.into(),
                reworded(m, r),
                rule,
                fill,
                Some(id),
            )
        }
        "schedule_pause_person" => {
            let who = c.account_id(st(r, "handle")?)?;
            c.post(
                &sess,
                &format!("/v1/admin/scheduled/{}/pause", enc(&who)),
                &json!({}),
            )
        }
        "still_here" => {
            if !has_repeat(c)? {
                return Ok(json!({}));
            }
            c.post(&sess, "/v1/still-here", &json!({}))
        }
        "scheduled" => list(c, &sess),
        "schedule_change" => change(c, &sess, st(r, "id")?, r),
        "schedule_skip" => {
            let id = st(r, "id")?;
            let at = r["at"]
                .as_i64()
                .context("invalid: at is one of its times (ms)")?;
            let skip = r["skip"].as_bool().unwrap_or(true);
            c.delete(
                &sess,
                &format!("/v1/scheduled/series/{}?at={at}&skip={skip}", enc(id)),
            )
        }
        "schedule_cancel" => {
            let id = st(r, "id")?;
            if crate::everyday::cancel_held(c, id)? {
                return Ok(json!({"id": id, "cancelled": true}));
            }
            let path = if id.starts_with("sr_") { "series/" } else { "" };
            c.delete(&sess, &format!("/v1/scheduled/{path}{}", enc(id)))
        }
        a => bail!("unknown action {a}"),
    }
}

/// The answer to "Send this even if I can't be reached?". Asked for what
/// goes out more than [`ASK_AFTER`] from now.
fn unreachable_of(r: &Value, at: i64) -> Result<Option<bool>> {
    let v = r["even_if_unreachable"].as_bool();
    ensure!(
        v.is_some() || at - now_ms() <= ASK_AFTER,
        "invalid: this goes out in more than three months; say even_if_unreachable: true to send it even if you can't be reached by then, or false to send it only if you used the app in the three months before"
    );
    Ok(v)
}

/// The fill-in words an action asks for: `fill: {language, due_day?}`.
fn fill_of(r: &Value) -> Result<Option<Fill>> {
    if r["fill"].is_null() {
        return Ok(None);
    }
    serde_json::from_value(r["fill"].clone())
        .map(Some)
        .map_err(|e| anyhow!("invalid: fill is {{language, due_day?}}: {e}"))
}

/// What a listed message was made from, as [`message_of`] takes it.
fn as_request(old: &Value, space: &str) -> Value {
    if old["kind"] == "comment" {
        json!({"post": old["post"], "parent": old["parent"], "body": old["body"]})
    } else {
        json!({"space": space, "title": old["title"], "body": old["body"], "type": old["type"]})
    }
}

/// How the next messages would read, and what each fill-in word stands for
/// in the first; nothing is sent or kept.
fn preview(r: &Value) -> Result<Value> {
    let rule = repeat_of(r)?.context("invalid: say how it repeats: repeat {every, time}")?;
    let fill = fill_of(r)?;
    let n = r["times"].as_u64().unwrap_or(3).clamp(1, 20) as usize;
    let texts: Vec<(&str, &str)> = ["title", "body"]
        .into_iter()
        .filter_map(|k| Some((k, r[k].as_str()?)))
        .collect();
    if let Some(f) = &fill {
        for (_, t) in &texts {
            f.check(t)?;
        }
    }
    let now = now_ms();
    let times = rule.times(now + 15_000, now + blastfurnace_proto::series::MAX_RUN, n)?;
    ensure!(!times.is_empty(), "invalid: it has no time to come");
    let next: Vec<Value> = times
        .iter()
        .map(|ts| {
            let mut v = json!({"at": ts});
            for (k, t) in &texts {
                v[*k] = json!(match &fill {
                    Some(f) => f.write(t, &rule, *ts),
                    None => t.to_string(),
                });
            }
            v
        })
        .collect();
    let mut words = json!({});
    if let Some(f) = &fill {
        for w in WORDS {
            if !w.starts_with("due.") || f.due_day.is_some() {
                words[*w] = json!(f.write(&format!("{{{{{w}}}}}"), &rule, times[0]));
            }
        }
    }
    Ok(json!({"repeat": rule, "next": next, "words": words}))
}

/// A series as people see it.
fn shown(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        // For devices that sign, not for people.
        o.remove("series");
        o.remove("wants");
    }
    if v["state"] == "active" {
        v["state"] = json!("repeating");
    }
    v
}

fn has_repeat(c: &Client) -> Result<bool> {
    Ok(c.with_store(|s| s.meta_get("server_capabilities"))?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .is_some_and(|v| v["features"][REPEAT].as_u64().unwrap_or(0) > 0))
}

fn list(c: &Client, sess: &Session) -> Result<Value> {
    let mut all = c
        .get(sess, "/v1/scheduled", T)?
        .as_array()
        .cloned()
        .unwrap_or_default();
    for x in &mut all {
        x.as_object_mut().map(|o| o.remove("event"));
    }
    all.extend(crate::everyday::held_list(c)?);
    if has_repeat(c)? {
        all.extend(series(c, sess)?.into_iter().map(shown));
    }
    all.sort_by_key(|x| x["at"].as_i64().unwrap_or(0));
    Ok(json!(all))
}

fn series(c: &Client, sess: &Session) -> Result<Vec<Value>> {
    Ok(c.get(sess, "/v1/scheduled/series", T)?
        .as_array()
        .cloned()
        .unwrap_or_default())
}

/// Signs a series and its first messages, and gives them to the server:
/// a new one, or with the id of an old one a change to that.
#[allow(clippy::too_many_arguments)]
fn start(
    c: &Client,
    sess: &Session,
    id: String,
    space: String,
    message: Message,
    repeat: Repeat,
    fill: Option<Fill>,
    replaces: Option<&str>,
) -> Result<Value> {
    ensure!(
        !c.seal_needed(&space)?,
        "invalid: a message can't repeat in an end-to-end encrypted space: its server can't hold your words, and this device may be off"
    );
    // Checked and cleaned once, here: every message is made from it.
    let mut op = fresh_op(&message);
    c.clean(&space, &mut op)?;
    let x = Series {
        v: 1,
        id,
        account: sess.account.clone(),
        device: sess.device.clone(),
        space,
        message: message_in(op)?,
        repeat,
        fill,
        at: now_ms(),
        sig: String::new(),
    }
    .sign(&c.device_key()?);
    x.check()?;
    let now = now_ms();
    let times = x.times(now + 15_000, now + HORIZON, MAX_AHEAD)?;
    ensure!(!times.is_empty(), "invalid: it has no time to come");
    let events = sign(c, sess, &x, &times)?;
    let mut b = json!({"series": x, "events": events});
    if let Some(id) = replaces {
        b["replaces"] = json!(id);
    }
    Ok(shown(c.post(sess, "/v1/scheduled/series", &b)?))
}

/// The messages of `x` at `times`, as many as one request may carry.
fn sign(c: &Client, sess: &Session, x: &Series, times: &[i64]) -> Result<Vec<Signed>> {
    let key = c.device_key()?;
    let mut out = vec![];
    let mut bytes = 0;
    for ts in times {
        let mut ev = Event::new(&x.space, &sess.account, &sess.device, x.op_at(*ts));
        ev.ts = *ts;
        let ev = ev.sign(&key);
        bytes += serde_json::to_string(&ev)?.len();
        if bytes > MAX_BYTES && !out.is_empty() {
            break;
        }
        out.push(ev);
    }
    Ok(out)
}

/// Changes a waiting message, a repeating one, or one that failed or
/// stopped (which then waits again): new words, another time or rule.
fn change(c: &Client, sess: &Session, id: &str, r: &Value) -> Result<Value> {
    ensure!(
        r["repeat"].is_null() || !timed(r),
        "invalid: give a time or a repeat rule"
    );
    if id.starts_with("sr_") {
        ensure!(
            !timed(r),
            "invalid: a repeating message changes its rule; to send it once, write a new one"
        );
        let old = series(c, sess)?
            .into_iter()
            .find(|x| x["id"] == id)
            .context("not found: no such repeating message")?;
        let x: Series = serde_json::from_value(old["series"].clone())?;
        // What this device signs again is what one of its owner's signed,
        // unless the caller gives all of it anew.
        check(c, sess, &x, true)?;
        let rule = repeat_of(r)?.unwrap_or(x.repeat);
        // `fill: null` in words: no fill-in words any more.
        let fill = match r.get("fill") {
            Some(Value::Null) => None,
            Some(_) => fill_of(r)?,
            None => x.fill,
        };
        return start(
            c,
            sess,
            x.id,
            x.space,
            reworded(x.message, r),
            rule,
            fill,
            None,
        );
    }
    ensure!(
        r["repeat"].is_null(),
        "invalid: that one goes out once; write a repeating one and cancel it"
    );
    let at = timed(r).then(|| when_of(r)).transpose()?;
    if let Some(v) = crate::everyday::change_held(c, id, at, |m| reworded(m, r))? {
        return Ok(v);
    }
    let all = c.get(sess, "/v1/scheduled", T)?;
    let old = all
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["id"] == id && x["state"] != "sent")
        .context("not found: no such scheduled message waiting")?;
    let space = st(old, "space")?;
    let ev: Signed = serde_json::from_value(old["event"].clone())?;
    check_signer(c, sess, &ev.event.author, &ev.event.device, true, |key| {
        ev.verify(key)
    })?;
    ensure!(
        ev.id == id && ev.event.space == space,
        "invalid: the server answered with another message"
    );
    let m = message_in(ev.event.op.clone())?;
    let at = match at.or(old["at"].as_i64()) {
        Some(t) => t,
        None => bail!("invalid: give at (a time) or in_minutes"),
    };
    let ev = c.sign_at(space, fresh_op(&reworded(m, r)), at)?;
    let mut b = json!({"event": ev});
    if old["even_if_unreachable"].is_null() || !r["even_if_unreachable"].is_null() {
        if let Some(v) = unreachable_of(r, at)? {
            b["even_if_unreachable"] = json!(v);
        }
    }
    c.put(sess, &format!("/v1/scheduled/{}", enc(id)), &b)
}

fn check(c: &Client, sess: &Session, x: &Series, gone: bool) -> Result<()> {
    check_signer(c, sess, &x.account, &x.device, gone, |key| x.verify(key))
}

/// Checks that a device of this person signed something the server kept.
/// `gone`: one that was signed out since will do, as when its owner starts
/// it again.
fn check_signer(
    c: &Client,
    sess: &Session,
    account: &str,
    device: &str,
    gone: bool,
    verify: impl FnOnce(&PublicDeviceKey) -> Result<()>,
) -> Result<()> {
    ensure!(account == sess.account, "forbidden: someone else's message");
    let d = match c.with_store(|s| s.device(device))? {
        Some(d) => d,
        // One this library hasn't heard of yet, as on a device that was
        // just signed in: the account's own list has it.
        None => {
            let me = c.get(sess, "/v1/me", T)?;
            let d = me["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|d| d["id"] == device)
                .context("not found: from a device this library doesn't know")?;
            blastfurnace_proto::DeviceInfo {
                id: device.into(),
                account: sess.account.clone(),
                public: st(d, "public")?.into(),
                name: d["name"].as_str().unwrap_or("").into(),
                revoked: d["revoked"].as_bool().unwrap_or(false),
            }
        }
    };
    ensure!(
        d.account == sess.account && (gone || !d.revoked),
        "forbidden: from a device that isn't one of yours any more"
    );
    let key = PublicDeviceKey::from_b64(&d.public)?;
    ensure!(
        key.id() == device,
        "forbidden: that device's key isn't its own"
    );
    verify(&key)?;
    // Where you keep a device log, a device the server added to your
    // account on its own isn't in it.
    ensure!(
        gone || crate::devicetrust::unapproved(c, sess)?
            .is_none_or(|u| !u.iter().any(|d| d == device)),
        "forbidden: your device log doesn't approve the device that wrote this"
    );
    Ok(())
}

/// Signs the next messages of your repeating ones, a few times a day.
pub(crate) fn top_up(c: &Client, sess: &Session) -> Result<()> {
    if !has_repeat(c)? {
        return Ok(());
    }
    let now = now_ms();
    let last = c
        .with_store(|s| s.meta_get(LOOKED))?
        .and_then(|v| serde_json::from_str::<(String, i64)>(&v).ok())
        .filter(|(a, _)| *a == sess.account)
        .map_or(0, |(_, at)| at);
    if (0..LOOK_EVERY).contains(&(now - last)) {
        return Ok(());
    }
    c.with_store(|s| s.meta_set(LOOKED, &serde_json::to_string(&(&sess.account, now))?))?;
    for v in series(c, sess)? {
        sign_wanted(c, sess, &v);
    }
    Ok(())
}

fn sign_wanted(c: &Client, sess: &Session, v: &Value) {
    if v["state"] != "active" || v["wants"].as_array().is_none_or(Vec::is_empty) {
        return;
    }
    if let Err(e) = more(c, sess, v) {
        eprintln!("repeating message {}: {e:#}", v["id"]);
    }
}

fn more(c: &Client, sess: &Session, v: &Value) -> Result<()> {
    let x: Series = serde_json::from_value(v["series"].clone())?;
    check(c, sess, &x, false)?;
    // Which times are wanted is the server's word; that they are times of
    // the series is checked here.
    let now = now_ms();
    let wants: std::collections::HashSet<i64> = v["wants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect();
    let times: Vec<i64> = x
        .times(now + 15_000, now + HORIZON, MAX_AHEAD)?
        .into_iter()
        .filter(|t| wants.contains(t))
        .collect();
    if times.is_empty() {
        return Ok(());
    }
    let events = sign(c, sess, &x, &times)?;
    c.post(
        sess,
        &format!("/v1/scheduled/series/{}/events", enc(&x.id)),
        &json!({"events": events}),
    )?;
    Ok(())
}
