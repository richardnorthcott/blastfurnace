// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alerts from Dash0 (feature `space_hooks.dash0`): a space hook of kind
//! `dash0` takes the JSON a Dash0 alerting webhook sends and keeps one post
//! per issue.
//!
//! Dash0 can't sign what it sends, only add fixed headers, so the hook's
//! secret comes as `Authorization: Bearer …`. Without a timestamp a replay
//! can't be told from the reminders Dash0 sends of an ongoing alert; both
//! find the post as it is and write nothing.

use crate::integrations::{check_card, held, link, run, Held, Row};
use crate::{blocking, ApiError, Shared};
use anyhow::{Context, Result};
use axum::http::StatusCode;
use blastfurnace_engine::Store;
use blastfurnace_proto::{links, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_hook_issues(
    hook TEXT NOT NULL,
    issue TEXT NOT NULL,
    post TEXT NOT NULL,
    shown TEXT NOT NULL,
    done INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(hook, issue)
);
"#;

/// How long an issue that ended is remembered.
const KEEP_MS: i64 = 90 * 86_400_000;

#[derive(Deserialize)]
struct Delivery {
    #[serde(rename = "type")]
    event: String,
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    issue: Issue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issue {
    id: String,
    #[serde(default)]
    dataset: Option<String>,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    labels: Vec<Value>,
    /// Dash0's page says `checkrule` in one place and `checkrules` in
    /// another, so one or a list is taken under either name.
    #[serde(default)]
    checkrules: Option<Value>,
    #[serde(default)]
    checkrule: Option<Value>,
    #[serde(default)]
    url: Option<String>,
}

/// What a delivery makes of its issue's post.
#[derive(Debug, PartialEq)]
pub(crate) struct Shown {
    pub title: String,
    pub body: String,
    pub card: Value,
    pub done: bool,
}

/// At most `max` bytes of `t`, cut between characters.
pub(crate) fn clip(t: &str, max: usize) -> String {
    let t = t.trim();
    if t.len() <= max {
        return t.to_string();
    }
    let mut end = max - '…'.len_utf8();
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &t[..end])
}

pub(crate) fn given(t: &Option<String>) -> Option<&str> {
    t.as_deref().map(str::trim).filter(|t| !t.is_empty())
}

/// A web address; anything else (Dash0's samples have placeholders) is none.
fn web(t: &str) -> Option<&str> {
    let t = t.trim();
    (t.starts_with("https://") || t.starts_with("http://"))
        .then_some(t)
        .filter(|t| links::check_strict(t, &[]).is_ok())
}

fn show(hook: &str, d: &Delivery) -> Result<Shown> {
    let i = &d.data.issue;
    let rules: Vec<&Value> = [&i.checkrules, &i.checkrule]
        .into_iter()
        .flatten()
        .flat_map(|v| match v {
            Value::Array(a) => a.iter().collect(),
            v => vec![v],
        })
        .filter(|v| v.is_object())
        .collect();
    let rule_name = |r: &Value| {
        r["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
    };
    let state = match d.event.as_str() {
        "alert.ongoing" => "Ongoing",
        "alert.resolved" => "Resolved",
        "alert.closed" => "Closed",
        "alert.superseded" => "Superseded",
        other => other.strip_prefix("alert.").unwrap_or(other),
    };
    let mut fields = vec![json!({"label": "Source", "value": hook})];
    let mut add = |label: &str, value: &str, link: bool| {
        // Two places are kept for the links.
        if value.trim().is_empty() || fields.len() >= if link { 20 } else { 18 } {
            return;
        }
        let mut value = clip(value, 490);
        // Text from a label never becomes a link of its own.
        if !link && links::link_scheme(&value).is_some() {
            value = format!("`{}`", value.replace('`', "'"));
        }
        fields.push(json!({"label": clip(label, 60), "value": value}));
    };
    add("State", state, false);
    for (label, v) in [
        ("Status", &i.status),
        ("Dataset", &i.dataset),
        ("Started", &i.start),
    ] {
        if let Some(v) = given(v) {
            add(label, v, false);
        }
    }
    let names: Vec<String> = rules.iter().filter_map(|r| rule_name(r)).collect();
    if !names.is_empty() {
        add("Check rule", &names.join(", "), false);
    }
    for l in &i.labels {
        let v = &l["value"];
        let text = v["stringValue"]
            .as_str()
            .or_else(|| v.as_str())
            .map(str::to_string)
            .or_else(|| match v {
                // Other kinds of value: {"intValue": 5} and the like.
                Value::Object(o) => o
                    .values()
                    .next()
                    .filter(|x| x.is_number() || x.is_boolean())
                    .map(Value::to_string),
                _ => None,
            });
        if let (Some(k), Some(t)) = (l["key"].as_str().filter(|k| !k.trim().is_empty()), text) {
            add(k, &t, false);
        }
    }
    if let Some(u) = i.url.as_deref().and_then(web) {
        add("Open in Dash0", u, true);
    }
    if let Some(u) = rules.iter().find_map(|r| r["url"].as_str().and_then(web)) {
        add("Open check rule", u, true);
    }
    let title = given(&i.summary)
        .map(str::to_string)
        .or_else(|| names.first().cloned())
        .unwrap_or_else(|| "Dash0 alert".into());
    let title = clip(&title.split_whitespace().collect::<Vec<_>>().join(" "), 200);
    let card = json!({"kind": "space_hook", "title": title, "fields": fields});
    check_card(&card)?;
    Ok(Shown {
        title,
        body: clip(given(&i.description).unwrap_or(""), 20_000),
        card,
        done: matches!(d.event.as_str(), "alert.resolved" | "alert.closed"),
    })
}

pub(crate) struct Known {
    post: String,
    shown: String,
    pub done: bool,
    /// Someone deleted the post, or it moved away.
    pub gone: bool,
    pub at: i64,
}

pub(crate) fn known(s: &Store, hook: &str, issue: &str) -> Result<Option<Known>> {
    s.conn()
        .query_row(
            "SELECT i.post, i.shown, i.done, COALESCE(p.deleted, 1), i.at FROM srv_hook_issues i
             LEFT JOIN posts p ON p.id = i.post WHERE i.hook = ?1 AND i.issue = ?2",
            [hook, issue],
            |r| {
                Ok(Known {
                    post: r.get(0)?,
                    shown: r.get(1)?,
                    done: r.get(2)?,
                    gone: r.get::<_, i64>(3)? != 0,
                    at: r.get(4)?,
                })
            },
        )
        .optional()
        .context("reading the hook's issues")
}

fn keep(s: &Store, hook: &str, issue: &str, post: &str, shown: &str, done: bool) -> Result<()> {
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_hook_issues(hook, issue, post, shown, done, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(hook, issue) DO UPDATE SET post = ?3, shown = ?4, done = ?5, at = ?6",
        params![hook, issue, post, shown, done, now],
    )?;
    s.conn().execute(
        "DELETE FROM srv_hook_issues WHERE done = 1 AND at < ?1",
        [now - KEEP_MS],
    )?;
    Ok(())
}

/// Drops what is known of an issue: its next delivery makes a new post.
pub(crate) fn forget(s: &Store, hook: &str, issue: &str) -> Result<()> {
    for table in ["srv_hook_issues", "srv_hook_seen_by"] {
        s.conn().execute(
            &format!("DELETE FROM {table} WHERE hook = ?1 AND issue = ?2"),
            [hook, issue],
        )?;
    }
    Ok(())
}

/// One delivery at a time, so two about a new issue don't both post it.
pub(crate) static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Takes one delivery, its secret already checked.
pub(crate) async fn take(srv: &Shared, row: Row, raw: Value) -> Result<Value, ApiError> {
    let bad = |e: String| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}"));
    let d: Delivery = serde_json::from_value(raw)
        .map_err(|e| bad(format!("this isn't an alert from Dash0: {e}")))?;
    let issue = d.data.issue.id.trim().to_string();
    if issue.is_empty() || issue.len() > 200 {
        return Err(bad("data.issue.id is empty or too long".into()));
    }
    let new = show(&row.name, &d)?;
    let _one = ONE.lock().await;
    write(srv, row, Some(issue), new).await
}

/// Makes an issue's post, or brings it up to date; without an issue, a post
/// of its own. [`ONE`] is held by the caller.
pub(crate) async fn write(
    srv: &Shared,
    row: Row,
    issue: Option<String>,
    new: Shown,
) -> Result<Value, ApiError> {
    let print = hex::encode(Sha256::digest(
        json!([new.title, new.body, new.card, new.done])
            .to_string()
            .as_bytes(),
    ));
    let space = row.spaces.first().cloned().unwrap_or_default();
    let hook = row.id.clone();

    let (s2, h2, i2) = (srv.clone(), hook.clone(), issue.clone());
    let before = blocking(move || {
        s2.with_store(|s| match &i2 {
            Some(i) => known(s, &h2, i),
            None => Ok(None),
        })
    })
    .await?;
    let answer = |post: &str, what: &str| json!({"post": post, "link": link(post), "did": what});
    if let Some(k) = &before {
        if k.gone {
            // Whoever deleted it doesn't want it back every ten minutes.
            return Ok(json!({"did": "nothing", "why": "its post was deleted"}));
        }
        if k.shown == print {
            return Ok(answer(&k.post, "nothing"));
        }
    } else if new.done {
        return Ok(json!({"did": "nothing", "why": "an alert that ended before it was posted"}));
    }

    let client: Held = held(srv, row).await?;
    let (post, what) = match &before {
        Some(k) => {
            run(
                client.get(),
                json!({"action": "edit_post", "post": k.post, "title": new.title, "body": new.body, "card": new.card}),
            )
            .await?;
            (k.post.clone(), "updated")
        }
        None => {
            let r = run(
                client.get(),
                json!({"action": "post", "space": space, "title": new.title, "body": new.body, "card": new.card}),
            )
            .await?;
            (r["post"].as_str().unwrap_or_default().to_string(), "posted")
        }
    };
    if new.done != before.as_ref().is_some_and(|k| k.done) {
        run(
            client.get(),
            json!({"action": "resolve", "post": post, "reopen": !new.done}),
        )
        .await?;
    }
    let (s2, p2, done) = (srv.clone(), post.clone(), new.done);
    if let Some(issue) = issue {
        blocking(move || s2.with_store(|s| keep(s, &hook, &issue, &p2, &print, done))).await?;
    }
    Ok(answer(&post, what))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(v: Value) -> Shown {
        show("Dash0", &serde_json::from_value(v).unwrap()).unwrap()
    }

    fn field<'a>(s: &'a Shown, label: &str) -> Option<&'a str> {
        s.card["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == label)
            .and_then(|f| f["value"].as_str())
    }

    #[test]
    fn a_card_from_either_spelling_and_no_link_but_a_web_one() {
        for key in ["checkrule", "checkrules"] {
            let rule = json!({"name": "High CPU", "url": "https://app.example/rule/1"});
            let rule = if key == "checkrules" {
                json!([rule])
            } else {
                rule
            };
            let mut issue = json!({
                "id": "a", "status": "critical", "dataset": "production", "summary": "CPU is high",
                "labels": [{"key": "team", "value": {"stringValue": "SRE"}},
                           {"key": "run", "value": {"stringValue": "javascript:alert(1)"}},
                           {"key": "count", "value": {"intValue": 5}}, {"nokey": 1}],
                "url": "<LINK_TO_FAILED_CHECK>"
            });
            issue[key] = rule;
            let s = read(json!({"type": "alert.ongoing", "data": {"issue": issue}}));
            assert_eq!(s.title, "CPU is high");
            assert!(!s.done);
            assert_eq!(field(&s, "Source"), Some("Dash0"));
            assert_eq!(field(&s, "Status"), Some("critical"));
            assert_eq!(field(&s, "Check rule"), Some("High CPU"));
            assert_eq!(field(&s, "team"), Some("SRE"));
            assert_eq!(field(&s, "count"), Some("5"));
            assert_eq!(field(&s, "run"), Some("`javascript:alert(1)`"));
            assert_eq!(field(&s, "Open in Dash0"), None);
            assert_eq!(
                field(&s, "Open check rule"),
                Some("https://app.example/rule/1")
            );
        }
    }

    #[test]
    fn long_and_many_values_still_make_a_card() {
        let labels: Vec<Value> = (0..60)
            .map(|n| json!({"key": format!("{}{n}", "é".repeat(80)), "value": {"stringValue": "語".repeat(900)}}))
            .collect();
        let s = read(
            json!({"type": "alert.closed", "data": {"issue": {"id": "a", "summary": "語".repeat(300),
                "labels": labels, "url": "https://app.example/i"}}}),
        );
        assert!(s.done && s.title.len() <= 200);
        assert_eq!(field(&s, "Open in Dash0"), Some("https://app.example/i"));
        // Nothing but an id: still a post.
        let s = read(json!({"type": "alert.new_kind", "data": {"issue": {"id": "a"}}}));
        assert_eq!(s.title, "Dash0 alert");
        assert_eq!(field(&s, "State"), Some("new_kind"));
    }
}
