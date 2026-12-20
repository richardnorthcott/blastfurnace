// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Importing through a tool's API, with the same clients the live
//! connectors use (tongs, Basecamp), for the whole history rather than the
//! recent window a connection starts with.

use super::model::{time_of, Bundle, Comment, Item, Person, Source, Task};
use crate::tongs::History;
use serde_json::Value;
use std::collections::HashMap;

/// A tool's history as a bundle. Item and comment ids are the tool's own,
/// as its connection keeps them, so connecting it later finds them.
pub(crate) fn from_history(h: History) -> Bundle {
    let source = Source::parse(h.tool.id()).unwrap_or(Source::Jira);
    let mut b = Bundle::new(source);
    b.base = h.base;
    let cid = b.container(&h.project.id, &h.project.name, "project");
    for p in &h.people {
        b.people.push(Person {
            id: format!("name:{}", p.name.to_lowercase()),
            name: p.name.clone(),
            email: p.extra.clone().filter(|e| e.contains('@')),
            handle: None,
        });
    }
    for it in h.items {
        let assignees = it
            .assignees
            .iter()
            .map(|n| b.person_named(n, None))
            .collect();
        let comments = it
            .comments
            .unwrap_or_default()
            .into_iter()
            .map(|c| Comment {
                id: c.id,
                author: b.person_named(&c.author, None),
                created: 0,
                body: c.body,
                ..Comment::default()
            })
            .collect();
        b.items.push(Item {
            id: it.id,
            key: it.key,
            container: cid.clone(),
            title: it.title,
            body: it.body,
            author: String::new(),
            created: it.updated,
            url: it.url,
            task: Some(Task {
                status: it.status,
                done: it.done,
                cancelled: false,
                assignees,
                due: it.due,
                priority: it.priority,
            }),
            pm: it.pm,
            labels: it.labels,
            comments,
            reactions: vec![],
            files: vec![],
            ..Item::default()
        });
    }
    if h.unread_comments > 0 {
        b.warnings.push(format!(
            "Comments of {} items weren't read (too many for one import); import again later to bring them in.",
            h.unread_comments
        ));
    }
    b
}

/// Basecamp's recordings as a bundle: projects are containers, to-dos
/// tracked items, messages discussions, comments comments. Ids are the
/// Basecamp connection's own keys (`todo:1`, `message:2`, `comment:3`).
pub fn from_basecamp(recs: Vec<(&'static str, Value)>) -> Bundle {
    let mut b = Bundle::new(Source::Basecamp);
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut comments = vec![];
    for (kind, r) in recs {
        let rid = r["id"].to_string();
        let who = r["creator"]["name"]
            .as_str()
            .unwrap_or("Someone")
            .to_string();
        let email = r["creator"]["email_address"].as_str().map(str::to_string);
        let author = b.person_named(&who, email.as_deref());
        let created = time_of(r["created_at"].as_str().unwrap_or(""));
        match kind {
            "Todo" | "Message" => {
                let bucket = r["bucket"]["id"].to_string();
                let bname = r["bucket"]["name"]
                    .as_str()
                    .unwrap_or("Basecamp")
                    .to_string();
                let container = b.container(&bucket, &bname, "project");
                let todo = kind == "Todo";
                let id = format!("{}:{rid}", if todo { "todo" } else { "message" });
                let title = if todo {
                    r["title"].as_str().or(r["content"].as_str())
                } else {
                    r["title"].as_str().or(r["subject"].as_str())
                }
                .unwrap_or("Basecamp")
                .to_string();
                let html = if todo {
                    r["description"].as_str()
                } else {
                    r["content"].as_str()
                };
                let task = todo.then(|| {
                    let done = r["completed"].as_bool().unwrap_or(false);
                    Task {
                        status: if done {
                            "Completed".into()
                        } else {
                            "Open".into()
                        },
                        done,
                        cancelled: false,
                        assignees: r["assignees"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|a| a["name"].as_str())
                            .map(str::to_string)
                            .collect(),
                        due: r["due_on"].as_str().and_then(super::model::day_of),
                        priority: None,
                    }
                });
                let mut labels = vec![];
                if let Some(l) = r["parent"]["title"].as_str().filter(|_| todo) {
                    labels.push(format!("list:{l}"));
                }
                at.insert(id.clone(), b.items.len());
                b.items.push(Item {
                    id,
                    container,
                    title,
                    body: crate::basecamp::text_of(html.unwrap_or("")),
                    author,
                    created,
                    url: r["app_url"].as_str().unwrap_or("").to_string(),
                    task,
                    labels,
                    ..Item::default()
                });
            }
            _ => comments.push((r, author, created, rid)),
        }
    }
    for (r, author, created, rid) in comments {
        let pid = r["parent"]["id"].to_string();
        let parent = match r["parent"]["type"].as_str() {
            Some("Todo") => format!("todo:{pid}"),
            Some("Message") => format!("message:{pid}"),
            _ => continue,
        };
        if let Some(&i) = at.get(&parent) {
            b.items[i].comments.push(Comment {
                id: format!("comment:{rid}"),
                author,
                created,
                body: crate::basecamp::text_of(r["content"].as_str().unwrap_or("")),
                ..Comment::default()
            });
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tongs;
    use serde_json::json;

    #[test]
    fn basecamp_recordings() {
        let recs = vec![
            (
                "Todo",
                json!({"id": 1, "title": "Order chairs", "completed": true, "due_on": "2024-02-01",
                "bucket": {"id": 9, "name": "Office"}, "parent": {"title": "Move"},
                "assignees": [{"name": "Aiko"}], "creator": {"name": "Ken", "email_address": "ken@acme.test"},
                "created_at": "2024-01-10T09:00:00.000Z", "app_url": "https://3.basecamp.com/1/buckets/9/todos/1"}),
            ),
            (
                "Message",
                json!({"id": 2, "subject": "Welcome", "content": "<div>Hi <b>all</b></div>",
                "bucket": {"id": 9, "name": "Office"}, "creator": {"name": "Aiko"}}),
            ),
            (
                "Comment",
                json!({"id": 3, "content": "<div>Done!</div>", "parent": {"id": 1, "type": "Todo"},
                "creator": {"name": "Aiko"}, "created_at": "2024-01-11T09:00:00.000Z"}),
            ),
        ];
        let b = from_basecamp(recs);
        assert_eq!(b.containers.len(), 1);
        assert_eq!(b.items.len(), 2);
        assert_eq!(b.items[0].id, "todo:1");
        assert!(b.items[0].task.as_ref().unwrap().done);
        assert_eq!(b.items[0].labels, vec!["list:Move"]);
        assert_eq!(b.items[0].comments[0].id, "comment:3");
        assert!(b.items[1].task.is_none());
        assert_eq!(
            b.person(&b.items[0].author).unwrap().email.as_deref(),
            Some("ken@acme.test")
        );
    }

    #[test]
    fn tool_history() {
        let h = History {
            tool: tongs::Tool::Linear,
            base: String::new(),
            project: tongs::Choice::new("team-1", "Engineering"),
            people: vec![tongs::Choice {
                extra: Some("ken@acme.test".into()),
                ..tongs::Choice::new("u1", "Ken")
            }],
            items: vec![tongs::Item {
                id: "uuid-1".into(),
                key: Some("ENG-1".into()),
                title: "Fix".into(),
                status: "Todo".into(),
                assignees: vec!["Ken".into()],
                comments: Some(vec![tongs::Comment {
                    id: "c1".into(),
                    author: "Ken".into(),
                    body: "On it".into(),
                    ..tongs::Comment::default()
                }]),
                ..tongs::Item::default()
            }],
            unread_comments: 0,
        };
        let b = from_history(h);
        assert_eq!(b.source, Source::Linear);
        assert_eq!(b.items[0].key.as_deref(), Some("ENG-1"));
        let who = &b.items[0].task.as_ref().unwrap().assignees[0];
        assert_eq!(
            b.person(who).unwrap().email.as_deref(),
            Some("ken@acme.test")
        );
        assert_eq!(b.items[0].comments[0].id, "c1");
    }
}
