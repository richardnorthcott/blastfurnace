// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alerts from FrontierStack (feature `space_hooks.frontierstack`): a space
//! hook of kind `frontierstack` takes the JSON its alert webhook sends and
//! keeps one post per problem, however many Macs see it.
//!
//! Several Macs may watch the same server and send to the same hook. An
//! alert's `subject` names what is wrong in a way that is the same on each
//! of them; without one the problem is that Mac's own. The post says which
//! Macs report it, and is resolved once none of them does. Like Dash0,
//! FrontierStack sends the hook's secret as `Authorization: Bearer …`.

use crate::hook_dash0::{clip, forget, given, known, write, Shown, ONE};
use crate::integrations::{check_card, Row};
use crate::{blocking, ApiError, Shared};
use anyhow::Result;
use axum::http::StatusCode;
use blastfurnace_engine::Store;
use blastfurnace_proto::{links, now_ms};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_hook_seen_by(
    hook TEXT NOT NULL,
    issue TEXT NOT NULL,
    source TEXT NOT NULL,
    name TEXT NOT NULL,
    problem INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    severity TEXT NOT NULL,
    area TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(hook, issue, source)
);
"#;

/// A problem that comes back this long after it was over is a new post.
const SAME_MS: i64 = 86_400_000;

/// The most Macs one problem is kept for.
const MAX_MACS: i64 = 50;

#[derive(Deserialize)]
struct Alert {
    event: String,
    status: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    severity: Option<String>,
    /// The Mac's name, and what tells it from another of the same name.
    host: String,
    #[serde(default)]
    mac: Option<String>,
    /// What is watched, as that Mac calls it.
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    area: Option<String>,
    /// What is wrong, the same on every Mac that sees it.
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    reminder: bool,
}

fn sha(v: &Value) -> String {
    hex::encode(Sha256::digest(v.to_string().as_bytes()))
}

impl Alert {
    fn source(&self) -> &str {
        given(&self.mac).unwrap_or(self.host.trim())
    }

    fn issue(&self) -> String {
        sha(&match (given(&self.subject), given(&self.id)) {
            (Some(s), _) => json!(["subject", s.to_lowercase()]),
            (None, Some(i)) => json!(["mac", self.source(), i]),
            (None, None) => json!(["title", self.source(), self.title.trim()]),
        })
    }

    fn headline(&self) -> String {
        let t = match given(&self.name) {
            Some(n) if !self.title.contains(n) => format!("{n}: {}", self.title),
            _ => self.title.clone(),
        };
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        match t.is_empty() {
            true => "FrontierStack alert".into(),
            false => clip(&t, 200),
        }
    }
}

struct Seen {
    name: String,
    problem: bool,
    title: String,
    body: String,
    severity: String,
    area: String,
}

/// Newest first.
fn seen(s: &Store, hook: &str, issue: &str) -> Result<Vec<Seen>> {
    Ok(s.conn()
        .prepare(
            "SELECT name, problem, title, body, severity, area FROM srv_hook_seen_by
             WHERE hook = ?1 AND issue = ?2 ORDER BY at DESC, rowid DESC",
        )?
        .query_map([hook, issue], |r| {
            Ok(Seen {
                name: r.get(0)?,
                problem: r.get(1)?,
                title: r.get(2)?,
                body: r.get(3)?,
                severity: r.get(4)?,
                area: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

/// Keeps what a Mac says. A Mac that says it is over keeps the words it
/// had for the problem.
fn note(s: &Store, hook: &str, issue: &str, a: &Alert, problem: bool) -> Result<()> {
    if problem {
        s.conn().execute(
            "INSERT INTO srv_hook_seen_by(hook, issue, source, name, problem, title, body, severity, area, at)
             SELECT ?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9
             WHERE (SELECT count(*) FROM srv_hook_seen_by WHERE hook = ?1 AND issue = ?2 AND source <> ?3) < ?10
             ON CONFLICT(hook, issue, source) DO UPDATE SET
                name = ?4, problem = 1, title = ?5, body = ?6, severity = ?7, area = ?8, at = ?9",
            params![
                hook,
                issue,
                a.source(),
                clip(&a.host, 80),
                a.headline(),
                clip(&a.body, 8_000),
                clip(given(&a.severity).unwrap_or(""), 40),
                clip(given(&a.area).unwrap_or(""), 60),
                now_ms(),
                MAX_MACS
            ],
        )?;
    } else {
        s.conn().execute(
            "UPDATE srv_hook_seen_by SET problem = 0, at = ?4 WHERE hook = ?1 AND issue = ?2 AND source = ?3",
            params![hook, issue, a.source(), now_ms()],
        )?;
    }
    Ok(())
}

/// The Macs' names, each once.
fn names(of: &[&Seen]) -> String {
    let mut v: Vec<&str> = vec![];
    for s in of {
        if !v.contains(&s.name.as_str()) {
            v.push(&s.name);
        }
    }
    v.sort_unstable();
    v.join(", ")
}

fn show(hook: &str, macs: &[Seen]) -> Result<Option<Shown>> {
    let (on, over): (Vec<&Seen>, Vec<&Seen>) = macs.iter().partition(|m| m.problem);
    let Some(first) = on.first().or(over.first()) else {
        return Ok(None);
    };
    let done = on.is_empty();
    let mut fields = vec![];
    let mut add = |label: &str, value: &str| {
        if value.trim().is_empty() {
            return;
        }
        let mut value = clip(value, 480);
        // Text from outside never becomes a link of its own.
        if links::link_scheme(&value).is_some() {
            value = format!("`{}`", value.replace('`', "'"));
        }
        fields.push(json!({"label": label, "value": value}));
    };
    add("Source", hook);
    add("State", if done { "Recovered" } else { "Ongoing" });
    add("Severity", &first.severity);
    add("Area", &first.area);
    add("Reported by", &names(&on));
    add("No longer reported by", &names(&over));
    let card = json!({"kind": "space_hook", "title": first.title, "fields": fields});
    check_card(&card)?;
    Ok(Some(Shown {
        title: first.title.clone(),
        body: first.body.clone(),
        card,
        done,
    }))
}

/// Takes one delivery, its secret already checked.
pub(crate) async fn take(srv: &Shared, row: Row, raw: Value) -> Result<Value, ApiError> {
    let bad = |e: &str| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}"));
    let _one = ONE.lock().await;
    if let Some(a) = too_old(&raw) {
        return problem_or_end(srv, row, a, true).await;
    }
    let a: Alert = serde_json::from_value(raw).map_err(|e| {
        bad(&format!(
            "this isn't an alert from a FrontierStack that can keep one post per problem: {e}"
        ))
    })?;
    if a.event != "frontierstack.alert" || a.host.trim().is_empty() {
        return Err(bad("this isn't an alert from FrontierStack"));
    }
    if [&a.mac, &a.id, &a.subject]
        .iter()
        .any(|v| v.as_deref().is_some_and(|t| t.len() > 500))
    {
        return Err(bad("mac, id and subject are at most 500 bytes"));
    }
    // It has been updated since: what was said about that is over.
    let old = update(&a.host, "", "");
    let (s2, h2, i2) = (srv.clone(), row.id.clone(), old.issue());
    let said =
        blocking(move || s2.with_store(|s| Ok(seen(s, &h2, &i2)?.iter().any(|m| m.problem))))
            .await?;
    if said {
        problem_or_end(srv, row.clone(), old, false).await?;
    }
    let problem = match a.status.as_str() {
        "problem" => true,
        "recovered" => false,
        "test" => {
            let card = json!({"kind": "space_hook", "title": "FrontierStack test", "fields": [
                {"label": "Source", "value": row.name}, {"label": "Mac", "value": clip(&a.host, 80)}]});
            check_card(&card)?;
            let new = Shown {
                title: a.headline(),
                body: clip(&a.body, 8_000),
                card,
                done: false,
            };
            // Each test shows, so it is a post of its own.
            return write(srv, row, None, new).await;
        }
        // Reports and digests aren't problems.
        _ => {
            return Ok(
                json!({"did": "nothing", "why": "only problems, their end and tests are posted"}),
            )
        }
    };
    problem_or_end(srv, row, a, problem).await
}

/// An alert from a FrontierStack from before alerts said what they are
/// about. Nothing tells its problems apart or says when one is over, so
/// there is one post for the Mac, which asks for the update and carries the
/// latest alert. It is over when the Mac sends one that does say.
fn too_old(raw: &Value) -> Option<Alert> {
    if raw["source"] != "FrontierStack" || !raw["event"].is_null() {
        return None;
    }
    let host = raw["host"].as_str().filter(|h| !h.trim().is_empty())?;
    let text = |k: &str| raw[k].as_str().unwrap_or("").trim();
    Some(update(host, text("title"), text("body")))
}

fn update(host: &str, title: &str, body: &str) -> Alert {
    let name = clip(host.trim(), 80);
    Alert {
        event: "frontierstack.alert".into(),
        status: "problem".into(),
        title: format!("Update FrontierStack on {name}"),
        body: format!(
            "FrontierStack on {name} is too old for this: its alerts don't say what they are about, so they can't each have a post here. Update FrontierStack on that Mac. Until then its latest alert is shown here, and nothing says when it is over.\n\nLatest alert: {title}\n\n{body}"
        ),
        severity: Some("warning".into()),
        host: host.into(),
        mac: None,
        id: Some("frontierstack:too-old".into()),
        name: None,
        area: None,
        subject: None,
        reminder: false,
    }
}

/// Posts a problem, adds to its post, or says there that it is over. The
/// caller holds [`ONE`].
async fn problem_or_end(
    srv: &Shared,
    row: Row,
    a: Alert,
    problem: bool,
) -> Result<Value, ApiError> {
    let hook = row.id.clone();
    let issue = a.issue();
    let (s2, h2, i2, name) = (srv.clone(), hook.clone(), issue.clone(), row.name.clone());
    let found = blocking(move || {
        s2.with_store(|s| {
            let mut before = known(s, &h2, &i2)?;
            if problem
                && before
                    .as_ref()
                    .is_some_and(|k| k.done && k.at < now_ms() - SAME_MS)
            {
                forget(s, &h2, &i2)?;
                before = None;
            }
            // A repeat isn't news, unless this Mac hadn't been heard yet.
            if problem && a.reminder && before.is_some() {
                let heard: bool = s
                    .conn()
                    .prepare("SELECT 1 FROM srv_hook_seen_by WHERE hook = ?1 AND issue = ?2 AND source = ?3 AND problem = 1")?
                    .exists([&h2, &i2, a.source()])?;
                if heard {
                    return Ok(None);
                }
            }
            note(s, &h2, &i2, &a, problem)?;
            let new = show(&name, &seen(s, &h2, &i2)?)?;
            // Whoever deleted the post doesn't want this one back, but may
            // the next time it happens.
            if let (Some(k), Some(n)) = (&before, &new) {
                if k.gone && n.done {
                    forget(s, &h2, &i2)?;
                    return Ok(None);
                }
            }
            Ok(new)
        })
    })
    .await?;
    match found {
        Some(new) => write(srv, row, Some(issue), new).await,
        None => Ok(json!({"did": "nothing", "why": "nothing new"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(v: Value) -> Alert {
        let mut a = json!({"event": "frontierstack.alert", "status": "problem", "title": "Down", "host": "Air"});
        a.as_object_mut()
            .unwrap()
            .extend(v.as_object().unwrap().clone());
        serde_json::from_value(a).unwrap()
    }

    #[test]
    fn the_same_problem_on_two_macs_and_two_problems_of_the_same_name() {
        let air =
            alert(json!({"mac": "a", "id": "job:1", "subject": "databases|db.example|mysql"}));
        let studio =
            alert(json!({"mac": "b", "id": "job:9", "subject": "Databases|db.example|MySQL"}));
        assert_eq!(air.issue(), studio.issue());
        // Each Mac's own MySQL is another one.
        let air = alert(json!({"mac": "a", "id": "svc:mysql"}));
        let studio = alert(json!({"mac": "b", "id": "svc:mysql"}));
        assert_ne!(air.issue(), studio.issue());
        assert_eq!(alert(json!({"name": "db1"})).headline(), "db1: Down");
    }
}
