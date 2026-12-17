// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trello's board JSON export (board menu, Print, export and share, JSON).
//!
//! Each card is an item on the board: its list is its status (and a
//! `list:` label), its labels are labels, its members are assignees, its
//! checklists go into the body as check boxes, attachments become links,
//! and `commentCard` actions are its comments. Archived cards are imported
//! as finished. Trello puts only the latest 1,000 actions in the export,
//! so older comments may be missing; the preview says so.

use super::model::{Bundle, Comment, Item, Person, Source, Task};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::HashMap;

pub fn read(v: &Value) -> Result<Bundle> {
    ensure!(
        v["cards"].is_array() && v["lists"].is_array(),
        "invalid: that isn't a Trello board export (no cards and lists)"
    );
    let mut b = Bundle::new(Source::Trello);
    let board = crate::tongs::sid(&v["id"]);
    b.scope = board.clone();
    let bname = v["name"].as_str().unwrap_or("Trello board").to_string();
    b.container(&board, &bname, "board");
    b.people = v["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some(Person {
                id: m["id"].as_str()?.to_string(),
                name: m["fullName"]
                    .as_str()
                    .or(m["username"].as_str())
                    .unwrap_or("")
                    .to_string(),
                email: None,
                handle: m["username"].as_str().map(str::to_string),
            })
        })
        .collect();
    let lists: HashMap<String, (String, bool)> = v["lists"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            (
                crate::tongs::sid(&l["id"]),
                (
                    l["name"].as_str().unwrap_or("").to_string(),
                    l["closed"].as_bool().unwrap_or(false),
                ),
            )
        })
        .collect();
    let labels: HashMap<String, String> = v["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let name = l["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .or(l["color"].as_str())
                .unwrap_or("")
                .to_string();
            (crate::tongs::sid(&l["id"]), name)
        })
        .collect();
    let mut checklists: HashMap<String, Vec<String>> = HashMap::new();
    for c in v["checklists"].as_array().into_iter().flatten() {
        let card = crate::tongs::sid(&c["idCard"]);
        let mut lines = vec![format!("**{}**", c["name"].as_str().unwrap_or("Checklist"))];
        let mut items: Vec<&Value> = c["checkItems"].as_array().into_iter().flatten().collect();
        items.sort_by(|a, b| {
            a["pos"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&b["pos"].as_f64().unwrap_or(0.0))
        });
        for i in items {
            let done = i["state"] == "complete";
            lines.push(format!(
                "- [{}] {}",
                if done { "x" } else { " " },
                i["name"].as_str().unwrap_or("")
            ));
        }
        checklists.entry(card).or_default().push(lines.join("\n"));
    }
    let mut comments: HashMap<String, Vec<Comment>> = HashMap::new();
    let actions = v["actions"].as_array().map(Vec::len).unwrap_or(0);
    let mut created: HashMap<String, i64> = HashMap::new();
    for a in v["actions"].as_array().into_iter().flatten() {
        let card = crate::tongs::sid(&a["data"]["card"]["id"]);
        match a["type"].as_str() {
            Some("commentCard") => {
                let who = &a["memberCreator"];
                let author = who["id"]
                    .as_str()
                    .filter(|id| b.person(id).is_some())
                    .map(str::to_string)
                    .unwrap_or_else(|| who["fullName"].as_str().unwrap_or("Someone").to_string());
                comments.entry(card).or_default().push(Comment {
                    id: crate::tongs::sid(&a["id"]),
                    author,
                    created: super::model::time_of(a["date"].as_str().unwrap_or("")),
                    body: a["data"]["text"].as_str().unwrap_or("").to_string(),
                    ..Comment::default()
                });
            }
            Some("createCard") => {
                created.insert(
                    card,
                    super::model::time_of(a["date"].as_str().unwrap_or("")),
                );
            }
            _ => {}
        }
    }
    if actions >= 1000 {
        b.warnings.push(
            "Trello's export holds only the latest 1,000 actions, so older comments may be missing. Import through the API (token) for all of them.".into(),
        );
    }
    for c in v["cards"].as_array().into_iter().flatten() {
        let id = crate::tongs::sid(&c["id"]);
        let (list, list_closed) = lists
            .get(&crate::tongs::sid(&c["idList"]))
            .cloned()
            .unwrap_or_default();
        let archived = c["closed"].as_bool().unwrap_or(false) || list_closed;
        let mut body = c["desc"].as_str().unwrap_or("").to_string();
        for cl in checklists.remove(&id).unwrap_or_default() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&cl);
        }
        let mut lbl: Vec<String> = c["idLabels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| labels.get(&crate::tongs::sid(l)).cloned())
            .filter(|l| !l.is_empty())
            .collect();
        if !list.is_empty() {
            lbl.push(format!("list:{list}"));
        }
        if archived {
            lbl.push("archived".into());
        }
        let files = c["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let url = a["url"].as_str()?;
                url.starts_with("https://").then(|| {
                    (
                        a["name"].as_str().unwrap_or("attachment").to_string(),
                        url.to_string(),
                    )
                })
            })
            .collect();
        // A card's id starts with its creation time, in seconds.
        let made = created
            .get(&id)
            .copied()
            .filter(|t| *t > 0)
            .unwrap_or_else(|| {
                i64::from_str_radix(id.get(..8).unwrap_or(""), 16).unwrap_or(0) * 1000
            });
        let mut cs = comments.remove(&id).unwrap_or_default();
        cs.sort_by_key(|c| c.created);
        b.items.push(Item {
            key: c["idShort"].as_i64().map(|n| format!("#{n}")),
            container: board.clone(),
            title: c["name"].as_str().unwrap_or("").to_string(),
            body,
            author: String::new(),
            created: made,
            url: c["shortUrl"]
                .as_str()
                .or(c["url"].as_str())
                .unwrap_or("")
                .to_string(),
            task: Some(Task {
                status: list.clone(),
                done: archived || c["dueComplete"].as_bool().unwrap_or(false),
                cancelled: false,
                assignees: c["idMembers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(crate::tongs::sid)
                    .collect(),
                due: c["due"].as_str().and_then(super::model::day_of),
                priority: None,
            }),
            labels: lbl,
            comments: cs,
            reactions: vec![],
            files,
            id,
            ..Item::default()
        });
    }
    b.items.sort_by_key(|i| i.created);
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cards_lists_checklists_and_comments() {
        let v = json!({
            "id": "5f0000000000000000000b01", "name": "Roadmap",
            "members": [{"id": "m1", "fullName": "Aiko Tanaka", "username": "aiko"}],
            "lists": [{"id": "l1", "name": "Doing"}, {"id": "l2", "name": "Done"}],
            "labels": [{"id": "lb1", "name": "design", "color": "green"}, {"id": "lb2", "name": "", "color": "red"}],
            "cards": [
                {"id": "65cb43a40000000000000c01", "idShort": 3, "name": "New logo", "desc": "Round", "idList": "l1",
                 "idLabels": ["lb1", "lb2"], "idMembers": ["m1"], "due": "2024-03-01T12:00:00.000Z", "closed": false,
                 "shortUrl": "https://trello.com/c/abc", "attachments": [{"name": "sketch", "url": "https://trello.com/1/cards/x/attachments/y"}]},
                {"id": "65cb43a40000000000000c02", "name": "Old site", "idList": "l2", "closed": true}
            ],
            "checklists": [{"idCard": "65cb43a40000000000000c01", "name": "Steps", "checkItems": [
                {"name": "Draw", "state": "complete", "pos": 1}, {"name": "Vote", "state": "incomplete", "pos": 2}]}],
            "actions": [{"id": "a1", "type": "commentCard", "date": "2024-02-14T09:00:00.000Z",
                         "data": {"text": "Love it", "card": {"id": "65cb43a40000000000000c01"}},
                         "memberCreator": {"id": "m1", "fullName": "Aiko Tanaka"}}]
        });
        let b = read(&v).unwrap();
        assert_eq!(b.items.len(), 2);
        let it = b.items.iter().find(|i| i.title == "New logo").unwrap();
        assert_eq!(it.body, "Round\n\n**Steps**\n- [x] Draw\n- [ ] Vote");
        assert_eq!(it.labels, vec!["design", "red", "list:Doing"]);
        let t = it.task.as_ref().unwrap();
        assert_eq!((t.status.as_str(), t.done), ("Doing", false));
        assert_eq!(t.assignees, vec!["m1"]);
        assert_eq!(t.due.as_deref(), Some("2024-03-01"));
        assert_eq!(it.comments[0].body, "Love it");
        assert_eq!(it.comments[0].author, "m1");
        assert_eq!(it.created, 0x65cb43a4 * 1000);
        assert_eq!(it.files.len(), 1);
        let old = b.items.iter().find(|i| i.title == "Old site").unwrap();
        assert!(old.task.as_ref().unwrap().done);
        assert!(old.labels.contains(&"archived".to_string()));
    }
}
