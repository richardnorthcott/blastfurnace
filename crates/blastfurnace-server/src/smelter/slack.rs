// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slack's workspace export: a ZIP of `users.json`, `channels.json` (and
//! `groups.json` for private channels, in exports that have them), and a
//! folder per channel of `YYYY-MM-DD.json` files of messages.
//!
//! A top-level message becomes an item, a thread reply (`thread_ts` other
//! than its own `ts`) a comment on its parent's item. Joins, leaves, topic
//! changes and other housekeeping are left out. Files become links (their
//! permalink, never `url_private`, whose `?t=` token is a credential).
//! Direct messages (`dms.json`, `mpims.json`) are not imported.

use super::model::{Bundle, Comment, Container, Item, Person, Source};
use super::zip::Archive;
use crate::slack::text;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek};

/// Subtypes that are housekeeping, not conversation.
const SKIP: &[&str] = &[
    "channel_join",
    "channel_leave",
    "channel_topic",
    "channel_purpose",
    "channel_name",
    "channel_archive",
    "channel_unarchive",
    "group_join",
    "group_leave",
    "group_topic",
    "group_purpose",
    "group_name",
    "group_archive",
    "group_unarchive",
    "pinned_item",
    "unpinned_item",
    "message_changed",
    "message_deleted",
    "bot_add",
    "bot_remove",
    "channel_convert_to_private",
    "huddle_thread",
];

fn json_of<R: Read + Seek>(a: &mut Archive<R>, name: &str) -> Result<Option<Value>> {
    let Some(e) = a.find(name).cloned() else {
        return Ok(None);
    };
    let bytes = a.read(&e)?;
    Ok(Some(
        serde_json::from_slice(&bytes).with_context(|| format!("invalid: {name} isn't JSON"))?,
    ))
}

fn people(v: &Value) -> Vec<Person> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| {
            let id = u["id"].as_str()?.to_string();
            let p = &u["profile"];
            let name = [
                p["real_name"].as_str(),
                u["real_name"].as_str(),
                p["display_name"].as_str(),
                u["name"].as_str(),
            ]
            .into_iter()
            .flatten()
            .find(|n| !n.trim().is_empty())
            .unwrap_or(&id)
            .trim()
            .to_string();
            Some(Person {
                id,
                name,
                email: p["email"].as_str().map(str::to_string),
                handle: u["name"].as_str().map(str::to_string),
            })
        })
        .collect()
}

/// A file as a link: its permalink, without any query (Slack's file links
/// can carry an access token).
fn file_link(f: &Value) -> Option<(String, String)> {
    let url = f["permalink"]
        .as_str()
        .or(f["url_private"].as_str())?
        .split(['?', '#'])
        .next()?
        .to_string();
    if !url.starts_with("https://") {
        return None;
    }
    let name = f["title"]
        .as_str()
        .or(f["name"].as_str())
        .unwrap_or("file")
        .to_string();
    Some((name, url))
}

fn reactions(m: &Value) -> Vec<String> {
    m["reactions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["name"].as_str().map(str::to_string))
        .collect()
}

/// Reads a Slack export.
pub fn read<R: Read + Seek>(mut a: Archive<R>, team_url: Option<&str>) -> Result<Bundle> {
    let mut b = Bundle::new(Source::Slack);
    let users = json_of(&mut a, "users.json")?
        .or(json_of(&mut a, "org_users.json")?)
        .unwrap_or_default();
    b.people = people(&users);
    let names: HashMap<String, (String, Option<String>)> = b
        .people
        .iter()
        .map(|p| (p.id.clone(), (p.name.clone(), None)))
        .collect();
    let mut chans: Vec<(Value, &str)> = vec![];
    if let Some(v) = json_of(&mut a, "channels.json")? {
        chans.extend(
            v.as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c, "channel")),
        );
    }
    if let Some(v) = json_of(&mut a, "groups.json")? {
        chans.extend(
            v.as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c, "private channel")),
        );
    }
    anyhow::ensure!(
        !chans.is_empty(),
        "invalid: that ZIP has no channels.json; is it a Slack workspace export?"
    );
    if a.find("dms.json").is_some() || a.find("mpims.json").is_some() {
        b.warnings
            .push("Direct messages in the export are not imported.".into());
    }
    let team = team_url.unwrap_or("");
    for (c, kind) in chans {
        let Some(cid) = c["id"].as_str().map(str::to_string) else {
            continue;
        };
        let cname = c["name"].as_str().unwrap_or(&cid).to_string();
        let topic = c["purpose"]["value"]
            .as_str()
            .filter(|t| !t.is_empty())
            .or(c["topic"]["value"].as_str())
            .unwrap_or("")
            .to_string();
        b.containers.push(Container {
            id: cid.clone(),
            name: cname.clone(),
            kind: kind.into(),
            topic: text::from_slack(&topic, &names),
        });
        // Its folder is named after the channel (or its id); days in order.
        let mut days: BTreeMap<String, super::zip::Entry> = BTreeMap::new();
        for e in &a.entries {
            if let Some((dir, file)) = e.name.rsplit_once('/') {
                let dir = dir.rsplit('/').next().unwrap_or(dir);
                if (dir == cname || dir == cid) && file.ends_with(".json") {
                    days.insert(file.to_string(), e.clone());
                }
            }
        }
        let mut roots: HashMap<String, usize> = HashMap::new();
        let mut replies: Vec<(String, Value)> = vec![];
        for (_, e) in days {
            let bytes = a.read(&e)?;
            let msgs: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid: {} isn't JSON", e.name))?;
            for m in msgs.as_array().into_iter().flatten() {
                let st = m["subtype"].as_str().unwrap_or("");
                if SKIP.contains(&st) || m["type"].as_str().is_some_and(|t| t != "message") {
                    continue;
                }
                let Some(ts) = m["ts"].as_str() else { continue };
                let thread = m["thread_ts"].as_str().filter(|t| *t != ts);
                if let Some(t) = thread {
                    replies.push((t.to_string(), m.clone()));
                    continue;
                }
                let (body, author) = message(m, &names);
                let id = format!("{cid}:{ts}");
                let mut title = text::title_of(&body);
                if title.is_empty() {
                    title = format!("{} in #{cname}", b.name_of(&author));
                }
                roots.insert(ts.to_string(), b.items.len());
                b.items.push(Item {
                    id,
                    key: None,
                    container: cid.clone(),
                    title,
                    body,
                    author,
                    created: super::model::time_of(ts),
                    url: text::permalink(team, &cid, ts, None),
                    task: None,
                    labels: vec![],
                    comments: vec![],
                    reactions: reactions(m),
                    files: m["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(file_link)
                        .collect(),
                    ..Item::default()
                });
            }
        }
        for (thread, m) in replies {
            let ts = m["ts"].as_str().unwrap_or("").to_string();
            let (body, author) = message(&m, &names);
            let files = m["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(file_link)
                .collect();
            match roots.get(&thread) {
                Some(&i) => b.items[i].comments.push(Comment {
                    id: format!("{cid}:{ts}"),
                    author,
                    created: super::model::time_of(&ts),
                    body,
                    reactions: reactions(&m),
                    files,
                }),
                // A reply whose parent isn't in the export: a post of its own.
                None => {
                    let mut title = text::title_of(&body);
                    if title.is_empty() {
                        title = format!("{} in #{cname}", b.name_of(&author));
                    }
                    b.items.push(Item {
                        id: format!("{cid}:{ts}"),
                        container: cid.clone(),
                        title,
                        body,
                        author,
                        created: super::model::time_of(&ts),
                        url: text::permalink(team, &cid, &ts, Some(&thread)),
                        reactions: reactions(&m),
                        files,
                        ..Item::default()
                    })
                }
            }
        }
    }
    for it in &mut b.items {
        it.comments.sort_by_key(|c| c.created);
    }
    b.items.sort_by_key(|i| i.created);
    Ok(b)
}

/// A message's text as Markdown, and who wrote it (a user id, or a bot's name).
fn message(m: &Value, names: &HashMap<String, (String, Option<String>)>) -> (String, String) {
    let body = text::from_slack(m["text"].as_str().unwrap_or(""), names);
    let author = m["user"]
        .as_str()
        .map(str::to_string)
        .or_else(|| m["username"].as_str().map(str::to_string))
        .or_else(|| m["bot_profile"]["name"].as_str().map(str::to_string))
        .unwrap_or_else(|| "Someone".into());
    (body, author)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub fn export() -> Vec<u8> {
        let users = json!([
            {"id": "U1", "name": "aiko", "real_name": "Aiko Tanaka", "profile": {"real_name": "Aiko Tanaka", "email": "aiko@acme.test"}},
            {"id": "U2", "name": "ken", "profile": {"real_name": "Ken Ito", "email": "ken@acme.test"}}
        ]);
        let chans = json!([{"id": "C1", "name": "general", "purpose": {"value": "Company-wide"}}]);
        let day = json!([
            {"type": "message", "subtype": "channel_join", "user": "U2", "ts": "1700000000.000100", "text": "<@U2> has joined"},
            {"type": "message", "user": "U1", "ts": "1700000100.000200", "text": "*Launch* plan for <@U2>", "thread_ts": "1700000100.000200",
             "reply_count": 1, "reactions": [{"name": "+1", "users": ["U2"], "count": 1}],
             "files": [{"id": "F1", "name": "plan.pdf", "title": "Plan", "permalink": "https://acme.slack.com/files/U1/F1/plan.pdf",
                        "url_private": "https://files.slack.com/files-pri/T1-F1/plan.pdf?t=signed-link-placeholder"}]},
            {"type": "message", "user": "U2", "ts": "1700000200.000300", "text": "Looks good", "thread_ts": "1700000100.000200"}
        ]);
        super::super::zip::write(&[
            ("users.json", users.to_string().as_bytes()),
            ("channels.json", chans.to_string().as_bytes()),
            ("general/2023-11-14.json", day.to_string().as_bytes()),
        ])
    }

    #[test]
    fn threads_reactions_files_and_people() {
        let a = Archive::open(std::io::Cursor::new(export()), Default::default()).unwrap();
        let b = read(a, Some("https://acme.slack.com/")).unwrap();
        assert_eq!(b.containers.len(), 1);
        assert_eq!(b.containers[0].topic, "Company-wide");
        assert_eq!(b.people[1].email.as_deref(), Some("ken@acme.test"));
        assert_eq!(b.items.len(), 1);
        let it = &b.items[0];
        assert_eq!(it.id, "C1:1700000100.000200");
        assert_eq!(it.body, "**Launch** plan for **Ken Ito**");
        assert_eq!(it.title, "Launch plan for Ken Ito");
        assert_eq!(it.author, "U1");
        assert_eq!(it.reactions, vec!["+1"]);
        assert_eq!(
            it.files,
            vec![(
                "Plan".to_string(),
                "https://acme.slack.com/files/U1/F1/plan.pdf".to_string()
            )]
        );
        assert!(it
            .url
            .starts_with("https://acme.slack.com/archives/C1/p1700000100000200"));
        assert_eq!(it.comments.len(), 1);
        assert_eq!(it.comments[0].body, "Looks good");
        assert_eq!(it.comments[0].created, 1_700_000_200_000);
    }
}
