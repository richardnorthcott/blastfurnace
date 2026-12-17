// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Meeting notes: minutes as posts, with their action items ready to become
//! to-dos.
//!
//! A space admin connects Granola or Fireflies with an API key. Every 10
//! minutes the server reads new meetings: each becomes a Discussion post
//! (the summary as its body) with a `meeting` card: date, attendees, source,
//! link and the action items found. Its "Make to-dos" button
//! (`meeting_tasks`) carries the items, so an app can let the person check,
//! assign (to people or Apprentices) and date them, then make them tasks on
//! the post in one step.
//!
//! Minutes from anywhere else (Otter, Fathom, Zoom, Google Meet, Teams, or
//! a Gathering's transcript) come in through `meeting_import`, the same way.
//!
//! Action items come from the tool when it lists them (Fireflies), from the
//! summary's "Action items" / "Next steps" section (Granola, imports), and
//! otherwise from the server's AI when one is set.

use crate::forge::{clip, Ctx};
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_meetings(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    provider TEXT NOT NULL,
    name TEXT NOT NULL,
    secret TEXT NOT NULL,
    base TEXT,
    cursor TEXT,
    last_sync INTEGER,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// Tools read with an API key, and where.
const PROVIDERS: &[(&str, &str, &str)] = &[
    ("granola", "Granola", "https://public-api.granola.ai"),
    ("fireflies", "Fireflies", "https://api.fireflies.ai"),
];

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("Blastfurnace (https://github.com/richardnorthcott/blastfurnace)")
        .build()?)
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

// MARK: action items

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub text: String,
    /// Who it's for, as the minutes name them.
    pub who: Option<String>,
}

impl Item {
    fn json(&self) -> Value {
        match &self.who {
            Some(w) => json!({"text": self.text, "who": w}),
            None => json!({"text": self.text}),
        }
    }
}

fn bullet(line: &str) -> Option<&str> {
    let t = line.trim();
    let t = t
        .strip_prefix("- [ ]")
        .or_else(|| t.strip_prefix("* [ ]"))
        .or_else(|| t.strip_prefix("- "))
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("• "))
        .or_else(|| {
            let d = t.find(['.', ')'])?;
            t[..d]
                .chars()
                .all(|c| c.is_ascii_digit())
                .then(|| &t[d + 1..])
        })?;
    let t = t.trim();
    (!t.is_empty()).then_some(t)
}

/// "Aiko: book the venue" or "Book the venue (Aiko)".
fn split_who(t: &str) -> Item {
    let t = t.trim().trim_matches('*').trim();
    if let Some((w, rest)) = t.split_once(':') {
        let w = w.trim().trim_matches('*').trim();
        if !w.is_empty() && w.split_whitespace().count() <= 3 && !rest.trim().is_empty() {
            return Item {
                text: rest.trim().to_string(),
                who: Some(w.to_string()),
            };
        }
    }
    if let Some(open) = t.rfind('(') {
        let inner = t[open + 1..].trim_end_matches(')').trim();
        let looks_like_time = inner.chars().all(|c| c.is_ascii_digit() || c == ':');
        if t.ends_with(')')
            && !inner.is_empty()
            && inner.split_whitespace().count() <= 3
            && !looks_like_time
        {
            return Item {
                text: t[..open].trim().to_string(),
                who: Some(inner.to_string()),
            };
        }
    }
    Item {
        text: t.to_string(),
        who: None,
    }
}

/// The bullets under an "Action items", "Next steps", "To-dos" or
/// "Follow-ups" heading in Markdown minutes.
pub fn items_in_markdown(md: &str) -> Vec<Item> {
    let mut out = vec![];
    let mut inside = false;
    for line in md.lines() {
        let t = line.trim();
        let heading = t.starts_with('#')
            || (t.starts_with("**") && t.ends_with("**") && t.len() > 4)
            || (t.ends_with(':') && bullet(t).is_none() && t.len() < 40);
        if heading {
            let h = t
                .trim_matches(|c| c == '#' || c == '*' || c == ':' || c == ' ')
                .to_lowercase();
            inside = [
                "action item",
                "next step",
                "to-do",
                "todo",
                "to do",
                "follow-up",
                "follow up",
                "tasks",
            ]
            .iter()
            .any(|k| h.contains(k));
            continue;
        }
        if inside {
            if let Some(b) = bullet(t) {
                out.push(split_who(b));
            }
        }
    }
    out
}

/// Fireflies' action items: "**Name**" lines, each followed by that
/// person's items (with a timestamp), or a plain list.
pub fn items_in_fireflies(v: &Value) -> Vec<Item> {
    let text = match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::String(s) => s.clone(),
        _ => String::new(),
    };
    let mut who: Option<String> = None;
    let mut out = vec![];
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("**") && t.ends_with("**") {
            who = Some(t.trim_matches('*').trim().to_string());
            continue;
        }
        let t = bullet(t).unwrap_or(t);
        // Drop a trailing (12:34) timestamp.
        let t = match t.rfind('(') {
            Some(i)
                if t.ends_with(')')
                    && t[i + 1..t.len() - 1]
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == ':') =>
            {
                t[..i].trim()
            }
            _ => t,
        };
        let mut item = split_who(t);
        if item.who.is_none() {
            item.who = who.clone();
        }
        out.push(item);
    }
    out
}

/// Asks the server's AI for the action items, when one is set.
async fn items_by_ai(srv: &Shared, minutes: &str) -> Vec<Item> {
    let Ok((cfg, key)) = srv.with_store(|s| {
        Ok((
            crate::ai::get(s)?,
            s.meta_get("ai_key")?.unwrap_or_default(),
        ))
    }) else {
        return vec![];
    };
    if !cfg.enabled() {
        return vec![];
    }
    let prompt = srv
        .with_store(|s| Ok(crate::guard::outbound(s, &clip(minutes, 40_000))))
        .unwrap_or_default();
    let system = "You read meeting minutes and list their action items. Answer with JSON only: \
        [{\"text\": \"what to do\", \"who\": \"name, if one is given\"}]. No other text. [] if there are none.";
    let Ok((answer, _)) = crate::ai::ask(&cfg, &key, system, &prompt).await else {
        return vec![];
    };
    let start = answer.find('[').unwrap_or(0);
    let end = answer.rfind(']').map(|e| e + 1).unwrap_or(answer.len());
    serde_json::from_str::<Vec<Value>>(answer.get(start..end).unwrap_or(""))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let text = v["text"].as_str()?.trim().to_string();
            (!text.is_empty()).then(|| Item {
                text,
                who: v["who"]
                    .as_str()
                    .map(str::trim)
                    .filter(|w| !w.is_empty())
                    .map(str::to_string),
            })
        })
        .take(30)
        .collect()
}

// MARK: posts

pub struct Meeting {
    pub key: String,
    pub title: String,
    pub when: String,
    pub attendees: Vec<String>,
    pub source: String,
    pub url: String,
    pub minutes: String,
    pub items: Vec<Item>,
}

fn card_for(m: &Meeting) -> Card {
    let mut fields = vec![];
    let mut add = |l: &str, v: String| {
        if !v.trim().is_empty() {
            fields.push(CardField {
                label: l.into(),
                value: clip(&v, 2000),
            });
        }
    };
    add("When", m.when.clone());
    add("Attendees", m.attendees.join(", "));
    add("Source", m.source.clone());
    add("Link", m.url.clone());
    add(
        "Action items",
        m.items
            .iter()
            .map(|i| match &i.who {
                Some(w) => format!("• {} ({w})", i.text),
                None => format!("• {}", i.text),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let mut actions = vec![];
    if !m.items.is_empty() {
        actions.push(CardAction {
            id: "tasks".into(),
            label: "Make to-dos".into(),
            action: "meeting_tasks".into(),
            params: json!({"items": m.items.iter().map(Item::json).collect::<Vec<_>>()}),
        });
    }
    Card {
        kind: "meeting".into(),
        title: clip(&m.title, 200),
        fields,
        actions,
    }
}

/// Posts meetings not seen before. Returns how many were new.
fn apply(
    s: &mut Store,
    bot: &crate::db::Bot,
    hook: &str,
    space: &str,
    meetings: &[Meeting],
) -> Result<usize> {
    let mut cx = Ctx {
        store: s,
        bot,
        hook,
        space,
        applied: vec![],
        woke: 0,
    };
    let mut n = 0;
    for m in meetings {
        if cx.link("meeting", &m.key)?.is_some() {
            continue;
        }
        let card = card_for(m);
        cx.create(
            "meeting",
            &m.key,
            PostType::Discussion,
            m.title.clone(),
            clip(&m.minutes, 60_000),
            None,
            Some(card),
        )?;
        n += 1;
    }
    Ok(n)
}

// MARK: Granola and Fireflies

fn ms_to_day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

async fn granola(
    base: &str,
    key: &str,
    since: Option<&str>,
) -> Result<(Vec<Meeting>, Option<String>)> {
    let h = http()?;
    let mut notes = vec![];
    let mut cursor: Option<String> = None;
    for _ in 0..3 {
        let mut q = vec![("page_size".to_string(), "30".to_string())];
        if let Some(s) = since {
            q.push(("created_after".into(), s.into()));
        }
        if let Some(c) = &cursor {
            q.push(("cursor".into(), c.clone()));
        }
        let qs: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect();
        let r = h
            .get(format!("{base}/v1/notes?{}", qs.join("&")))
            .bearer_auth(key)
            .send()
            .await?;
        ensure!(r.status().is_success(), "Granola answered {}", r.status());
        let v: Value = r.json().await?;
        notes.extend(v["notes"].as_array().cloned().unwrap_or_default());
        cursor = v["cursor"].as_str().map(str::to_string);
        if v["hasMore"] != true || cursor.is_none() {
            break;
        }
    }
    let newest = notes
        .iter()
        .filter_map(|n| n["created_at"].as_str())
        .max()
        .map(str::to_string);
    let mut out = vec![];
    for n in notes.iter().rev() {
        let Some(id) = n["id"].as_str() else { continue };
        if !n["deleted_at"].is_null() {
            continue;
        }
        let r = h
            .get(format!("{base}/v1/notes/{}", enc(id)))
            .bearer_auth(key)
            .send()
            .await?;
        if !r.status().is_success() {
            continue;
        }
        let d: Value = r.json().await?;
        let minutes = d["summary_markdown"]
            .as_str()
            .or(d["summary_text"].as_str())
            .unwrap_or("")
            .to_string();
        let attendees = d["attendees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                a["name"]
                    .as_str()
                    .or(a["email"].as_str())
                    .map(str::to_string)
            })
            .collect();
        out.push(Meeting {
            key: format!("granola:{id}"),
            title: d["title"]
                .as_str()
                .filter(|t| !t.is_empty())
                .unwrap_or("Meeting")
                .to_string(),
            when: d["calendar_event"]["start_time"]
                .as_str()
                .or(d["created_at"].as_str())
                .unwrap_or("")
                .to_string(),
            attendees,
            source: "Granola".into(),
            url: d["web_url"].as_str().unwrap_or("").to_string(),
            items: items_in_markdown(&minutes),
            minutes,
        });
    }
    Ok((out, newest))
}

const FIREFLIES_QUERY: &str = "query Recent($fromDate: DateTime, $limit: Int) { transcripts(fromDate: $fromDate, limit: $limit) { \
    id title date transcript_url participants summary { overview action_items } } }";

async fn fireflies(
    base: &str,
    key: &str,
    since: Option<&str>,
) -> Result<(Vec<Meeting>, Option<String>)> {
    let r = http()?
        .post(format!("{base}/graphql"))
        .bearer_auth(key)
        .json(&json!({"query": FIREFLIES_QUERY, "variables": {"fromDate": since, "limit": 25}}))
        .send()
        .await?;
    ensure!(r.status().is_success(), "Fireflies answered {}", r.status());
    let v: Value = r.json().await?;
    if let Some(e) = v["errors"][0]["message"].as_str() {
        bail!("Fireflies: {e}");
    }
    let list = v["data"]["transcripts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut newest: Option<i64> = None;
    let mut out = vec![];
    for t in list.iter().rev() {
        let Some(id) = t["id"].as_str() else { continue };
        let at = t["date"].as_f64().map(|d| d as i64).unwrap_or(0);
        newest = Some(newest.map_or(at, |n| n.max(at)));
        let overview = t["summary"]["overview"].as_str().unwrap_or("").to_string();
        let items = items_in_fireflies(&t["summary"]["action_items"]);
        let mut minutes = overview;
        if !items.is_empty() {
            minutes.push_str("\n\n## Action items\n");
            for i in &items {
                minutes.push_str(&format!(
                    "\n- {}{}",
                    i.who.as_ref().map(|w| format!("{w}: ")).unwrap_or_default(),
                    i.text
                ));
            }
        }
        out.push(Meeting {
            key: format!("fireflies:{id}"),
            title: t["title"]
                .as_str()
                .filter(|x| !x.is_empty())
                .unwrap_or("Meeting")
                .to_string(),
            when: ms_to_day(at),
            attendees: t["participants"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect(),
            source: "Fireflies".into(),
            url: t["transcript_url"].as_str().unwrap_or("").to_string(),
            minutes,
            items,
        });
    }
    // Fireflies takes an ISO time; one ms past the newest.
    let next = newest
        .and_then(|n| chrono::DateTime::from_timestamp_millis(n + 1))
        .map(|d| d.to_rfc3339());
    Ok((out, next))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Reads new meetings from one connection.
pub async fn sync(srv: &Shared, id: &str) -> Result<usize> {
    let (space, provider, secret, base, cursor): (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    ) = srv.with_store(|s| {
        s.conn()
            .query_row(
                "SELECT space, provider, secret, base, cursor FROM srv_meetings WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .context("no such meeting-notes connection")
    })?;
    let key: Value = serde_json::from_str(&secret)?;
    let key = key["api_key"].as_str().unwrap_or("").to_string();
    let base = base.unwrap_or_else(|| {
        PROVIDERS
            .iter()
            .find(|p| p.0 == provider)
            .map(|p| p.2.to_string())
            .unwrap_or_default()
    });
    let (mut meetings, next) = match provider.as_str() {
        "granola" => granola(&base, &key, cursor.as_deref()).await?,
        "fireflies" => fireflies(&base, &key, cursor.as_deref()).await?,
        p => bail!("unknown provider {p}"),
    };
    for m in &mut meetings {
        if m.items.is_empty() && !m.minutes.trim().is_empty() {
            m.items = items_by_ai(srv, &m.minutes).await;
        }
    }
    let (srv2, id2) = (srv.clone(), id.to_string());
    let n = blocking(move || srv2.with_store(|s| apply(s, &srv2.bot, &id2, &space, &meetings)))
        .await
        .map_err(|e| anyhow!(e.1))?;
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_meetings SET cursor = coalesce(?2, cursor), last_sync = ?3, error = NULL WHERE id = ?1",
            params![id, next, now_ms()],
        )?;
        Ok(())
    })?;
    if n > 0 {
        srv.notify();
    }
    Ok(n)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(40)).await;
        loop {
            let ids: Vec<String> = srv
                .with_store(|s| {
                    let mut q = s.conn().prepare("SELECT id FROM srv_meetings")?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            for id in ids {
                if let Err(e) = sync(&srv, &id).await {
                    let msg = format!("{e:#}");
                    crate::report!("meetings: {id}: {msg}");
                    let _ = srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_meetings SET error = ?2 WHERE id = ?1",
                            params![id, clip(&msg, 300)],
                        )?;
                        Ok(())
                    });
                }
            }
            tokio::time::sleep(Duration::from_secs(10 * 60)).await;
        }
    });
}

// MARK: HTTP

#[derive(Deserialize)]
struct AddB {
    space: String,
    provider: String,
    api_key: String,
    #[serde(default)]
    name: Option<String>,
    /// For tests: another address (http://127.0.0.1 in debug builds).
    #[serde(default)]
    base: Option<String>,
}

async fn add_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AddB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let id = blocking(move || {
        s2.with_store(|s| {
            ensure!(can_manage(s, &b.space, &a.account)?, "forbidden: space admins connect meeting notes");
            ensure!(s.role(&b.space, &s2.bot.account)?.is_some(), "add @furnace to the space as an agent first; it signs the meetings' posts");
            let p = PROVIDERS
                .iter()
                .find(|p| p.0 == b.provider)
                .context("invalid: provider is granola or fireflies (bring in others with meeting_import)")?;
            ensure!(!b.api_key.trim().is_empty(), "invalid: {} needs an API key", p.1);
            if let Some(base) = &b.base {
                ensure!(cfg!(debug_assertions) && base.starts_with("http://127.0.0.1:"), "invalid: base is only for tests");
            }
            let id = new_id("mt");
            s.conn().execute(
                "INSERT INTO srv_meetings(id, space, provider, name, secret, base, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, b.space, p.0, b.name.clone().unwrap_or_else(|| p.1.to_string()), json!({"api_key": b.api_key.trim()}).to_string(), b.base, a.account, now_ms()],
            )?;
            db::audit(s, &a.account, "meetings_added", &format!("{id} {}", p.0))?;
            Ok(id)
        })
    })
    .await?;
    let n = sync(&srv, &id).await;
    if let Err(e) = &n {
        let msg = format!("{e:#}");
        let id2 = id.clone();
        let _ = srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_meetings SET error = ?2 WHERE id = ?1",
                params![id2, clip(&msg, 300)],
            )?;
            Ok(())
        });
    }
    Ok(Json(
        json!({"id": id, "meetings": n.as_ref().ok(), "error": n.err().map(|e| format!("{e:#}"))}),
    ))
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let mut st = s.conn().prepare(
                    "SELECT id, space, provider, name, last_sync, error FROM srv_meetings WHERE (?1 IS NULL OR space = ?1) ORDER BY created_at",
                )?;
                let rows: Vec<Value> = st
                    .query_map([&q.space], |r| {
                        Ok(json!({"id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "provider": r.get::<_, String>(2)?,
                                  "name": r.get::<_, String>(3)?, "last_sync": r.get::<_, Option<i64>>(4)?, "error": r.get::<_, Option<String>>(5)?}))
                    })?
                    .collect::<Result<_, _>>()?;
                let mut out = vec![];
                for v in rows {
                    if s.role(v["space"].as_str().unwrap_or(""), &a.account)?.is_some() {
                        out.push(v);
                    }
                }
                Ok(json!(out))
            })
        })
        .await?,
    ))
}

fn space_of(s: &Store, id: &str) -> Result<String> {
    s.conn()
        .query_row("SELECT space FROM srv_meetings WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("no such meeting-notes connection")
}

async fn remove_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            let space = space_of(s, &id)?;
            ensure!(
                can_manage(s, &space, &a.account)?,
                "forbidden: space admins disconnect meeting notes"
            );
            s.conn()
                .execute("DELETE FROM srv_meetings WHERE id = ?1", [&id])?;
            db::audit(s, &a.account, "meetings_removed", &id)
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

async fn sync_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (s2, id2) = (srv.clone(), id.clone());
    blocking(move || {
        s2.with_store(|s| {
            let space = space_of(s, &id2)?;
            ensure!(
                s.role(&space, &a.account)?.is_some(),
                "forbidden: not in that space"
            );
            Ok(())
        })
    })
    .await?;
    let n = sync(&srv, &id).await?;
    Ok(Json(json!({"ok": true, "meetings": n})))
}

#[derive(Deserialize)]
struct ImportB {
    space: String,
    title: String,
    minutes: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    when: Option<String>,
    #[serde(default)]
    attendees: Vec<String>,
    /// The source's own id, so importing twice doesn't post twice.
    #[serde(default)]
    id: Option<String>,
}

async fn import_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ImportB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if b.title.trim().is_empty() || b.minutes.trim().is_empty() || b.minutes.len() > 500_000 {
        return Err(
            anyhow!("invalid: a meeting needs a title and minutes (up to 500,000 bytes)").into(),
        );
    }
    let s2 = srv.clone();
    let (space, acct) = (b.space.clone(), a.account.clone());
    blocking(move || {
        s2.with_store(|s| {
            ensure!(
                matches!(
                    s.role(&space, &acct)?.as_deref(),
                    Some("owner" | "admin" | "member")
                ),
                "forbidden: members of the space bring in minutes"
            );
            ensure!(
                s.role(&space, &s2.bot.account)?.is_some(),
                "add @furnace to the space as an agent first; it signs the meetings' posts"
            );
            Ok(())
        })
    })
    .await?;
    let source = b.source.clone().unwrap_or_else(|| "Imported".into());
    let mut items = items_in_markdown(&b.minutes);
    if items.is_empty() {
        items = items_by_ai(&srv, &b.minutes).await;
    }
    let key = format!(
        "import:{}:{}",
        source.to_lowercase(),
        b.id.clone().unwrap_or_else(|| new_id("m"))
    );
    let m = Meeting {
        key: key.clone(),
        title: b.title.trim().to_string(),
        when: b.when.clone().unwrap_or_else(|| ms_to_day(now_ms())),
        attendees: b.attendees.clone(),
        source,
        url: b.url.clone().unwrap_or_default(),
        minutes: b.minutes.clone(),
        items,
    };
    let n_items = m.items.len();
    let s2 = srv.clone();
    let space = b.space.clone();
    let post = blocking(move || {
        s2.with_store(|s| {
            apply(s, &s2.bot, "import", &space, std::slice::from_ref(&m))?;
            let p: String = s
                .conn()
                .query_row("SELECT post FROM srv_forge_links WHERE hook = 'import' AND kind = 'meeting' AND key = ?1", [&key], |r| r.get(0))?;
            Ok(p)
        })
    })
    .await?;
    srv.notify();
    Ok(Json(json!({"post": post, "action_items": n_items})))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/meetings", get(list_route).post(add_route))
        .route("/v1/meetings/import", post(import_route))
        .route("/v1/meetings/{id}", delete(remove_route))
        .route("/v1/meetings/{id}/sync", post(sync_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_action_items() {
        let md = "## Summary\nWe met.\n\n### Action items\n- [ ] Aiko: book the venue\n- Send the deck (Ken)\n1. Order samples\n\n## Other\n- not this";
        let items = items_in_markdown(md);
        assert_eq!(
            items,
            vec![
                Item {
                    text: "book the venue".into(),
                    who: Some("Aiko".into())
                },
                Item {
                    text: "Send the deck".into(),
                    who: Some("Ken".into())
                },
                Item {
                    text: "Order samples".into(),
                    who: None
                },
            ]
        );
        let ff = items_in_fireflies(&json!("**Mia Chen**\nShare the budget (05:12)\nCall the printer (12:40)\n\n**Ken**\nBook flights"));
        assert_eq!(ff.len(), 3);
        assert_eq!(
            ff[0],
            Item {
                text: "Share the budget".into(),
                who: Some("Mia Chen".into())
            }
        );
        assert_eq!(ff[2].who.as_deref(), Some("Ken"));
    }
}
