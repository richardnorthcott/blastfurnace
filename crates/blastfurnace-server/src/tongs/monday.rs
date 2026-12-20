// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! monday.com, over its GraphQL API (`https://api.monday.com/v2`, version
//! 2025-04) with a personal API token in `Authorization`. Follows one
//! board's items. The board's columns are found by type: the first status
//! column (other than one titled Priority) is the item's status, a status
//! column titled Priority its priority, the first people column its
//! assignees, the first date column its due date and the first tags column
//! its labels. A status label counts as finished when the column marks it
//! done (`done_colors`), or, failing that, when it's called Done. Updates
//! are the item's comments. monday can't ask for items changed since a
//! time, so each sync pages through the board and keeps those updated
//! since the last one.

use super::{day_of, done_name, ms_of, opt, sid, Api, Choice, Comment, Item};
use anyhow::{Context, Result};
use serde_json::{json, Value};

const ITEM: &str = "id name url updated_at column_values { id type text }
    updates(limit: 25) { id text_body creator { name } }";

/// The columns that matter, by id.
#[derive(Debug, Default, Clone)]
pub struct Cols {
    pub status: Option<String>,
    pub priority: Option<String>,
    pub people: Option<String>,
    pub date: Option<String>,
    pub tags: Option<String>,
    pub labels: Vec<Choice>,
}

pub fn cols_of(columns: &Value) -> Cols {
    let mut c = Cols::default();
    for col in columns.as_array().into_iter().flatten() {
        let id = sid(&col["id"]);
        let title = col["title"].as_str().unwrap_or("");
        match col["type"].as_str().unwrap_or("") {
            "status" | "color" if title.eq_ignore_ascii_case("priority") => {
                c.priority.get_or_insert(id);
            }
            "status" | "color" if c.status.is_none() => {
                let s: Value = col["settings_str"]
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                let done: Vec<String> = s["done_colors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(sid)
                    .collect();
                let mut labels: Vec<(i64, String)> = s["labels"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, v)| Some((k.parse().ok()?, opt(v)?)))
                    .collect();
                labels.sort();
                c.labels = labels
                    .into_iter()
                    .map(|(i, name)| Choice {
                        done: if done.is_empty() {
                            done_name(&name)
                        } else {
                            done.contains(&i.to_string())
                        },
                        ..Choice::new(&name, &name)
                    })
                    .collect();
                c.status = Some(id);
            }
            "people" | "multiple-person" => {
                c.people.get_or_insert(id);
            }
            "date" => {
                c.date.get_or_insert(id);
            }
            "tags" => {
                c.tags.get_or_insert(id);
            }
            _ => {}
        }
    }
    c
}

pub fn map_item(cols: &Cols, v: &Value) -> Item {
    let text = |col: &Option<String>| {
        col.as_ref().and_then(|id| {
            v["column_values"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| sid(&c["id"]) == *id)
                .and_then(|c| opt(&c["text"]))
        })
    };
    let split = |s: Option<String>| -> Vec<String> {
        s.map(|s| {
            s.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default()
    };
    let status = text(&cols.status).unwrap_or_default();
    let done = cols
        .labels
        .iter()
        .find(|l| l.name == status)
        .map(|l| l.done)
        .unwrap_or_else(|| done_name(&status));
    Item {
        pm: None,
        group: false,
        id: sid(&v["id"]),
        key: None,
        title: v["name"].as_str().unwrap_or("").to_string(),
        body: String::new(),
        url: v["url"].as_str().unwrap_or("").to_string(),
        status,
        done,
        assignees: split(text(&cols.people)),
        priority: text(&cols.priority),
        due: text(&cols.date).as_deref().and_then(day_of),
        labels: split(text(&cols.tags)),
        updated: ms_of(v["updated_at"].as_str().unwrap_or("")),
        comments: v["updates"].as_array().map(|us| {
            let mut cs: Vec<Comment> = us
                .iter()
                .map(|u| Comment {
                    id: sid(&u["id"]),
                    author: opt(&u["creator"]["name"]).unwrap_or_else(|| "Someone".into()),
                    body: u["text_body"].as_str().unwrap_or("").trim().to_string(),
                    ..Comment::default()
                })
                .collect();
            // monday answers newest first.
            cs.reverse();
            cs
        }),
        ..Item::default()
    }
}

async fn columns(a: &Api) -> Result<Cols> {
    let d = a
        .gql(
            "query($b: [ID!]) { boards(ids: $b) { columns { id title type settings_str } } }",
            json!({"b": [a.project]}),
        )
        .await?;
    Ok(cols_of(&d["boards"][0]["columns"]))
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let mut out = vec![];
    for page in 1..=5 {
        let d = a
            .gql(
                "query($p: Int) { boards(limit: 100, page: $p, state: active) { id name type workspace { name } } }",
                json!({"p": page}),
            )
            .await?;
        let bs = d["boards"].as_array().cloned().unwrap_or_default();
        out.extend(
            bs.iter()
                .filter(|b| b["type"].as_str().is_none_or(|t| t == "board"))
                .map(|b| Choice {
                    extra: opt(&b["workspace"]["name"])
                        .map(|w| format!("{w} / {}", b["name"].as_str().unwrap_or(""))),
                    ..Choice::new(sid(&b["id"]), b["name"].as_str().unwrap_or(""))
                }),
        );
        if bs.len() < 100 {
            break;
        }
    }
    Ok(out)
}

pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    Ok(columns(a).await?.labels)
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let cols = columns(a).await?;
    let first = format!(
        "query($b: [ID!]) {{ boards(ids: $b) {{ items_page(limit: 100) {{ cursor items {{ {ITEM} }} }} }} }}"
    );
    let next = format!(
        "query($c: String!) {{ next_items_page(limit: 100, cursor: $c) {{ cursor items {{ {ITEM} }} }} }}"
    );
    let mut out = vec![];
    let mut d = a.gql(&first, json!({"b": [a.project]})).await?;
    let mut page = d["boards"][0]["items_page"].take();
    for _ in 0..30 {
        out.extend(
            page["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| map_item(&cols, i))
                .filter(|i| since.is_none_or(|t| i.updated >= t)),
        );
        let Some(c) = opt(&page["cursor"]) else { break };
        d = a.gql(&next, json!({"c": c})).await?;
        page = d["next_items_page"].take();
    }
    Ok(out)
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    let cols = columns(a).await?;
    let d = a
        .gql(
            &format!("query($i: [ID!]) {{ items(ids: $i) {{ {ITEM} }} }}"),
            json!({"i": [id]}),
        )
        .await?;
    Ok(map_item(&cols, &d["items"][0]))
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    Ok(item(a, id).await?.comments.unwrap_or_default())
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let d = a
        .gql(
            "mutation($i: ID!, $b: String!) { create_update(item_id: $i, body: $b) { id } }",
            json!({"i": id, "b": text}),
        )
        .await?;
    Ok(sid(&d["create_update"]["id"]))
}

async fn change(a: &Api, id: &str, col: &str, value: Value) -> Result<()> {
    a.gql(
        "mutation($b: ID!, $i: ID!, $c: String!, $v: JSON!) { change_column_value(board_id: $b, item_id: $i, column_id: $c, value: $v) { id } }",
        json!({"b": a.project, "i": id, "c": col, "v": value}),
    )
    .await?;
    Ok(())
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    let col = columns(a)
        .await?
        .status
        .context("invalid: this board has no status column")?;
    change(a, id, &col, json!({"label": to.name})).await
}

pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let d = a
        .gql(
            "query { users(limit: 500, kind: non_guests) { id name email enabled } }",
            json!({}),
        )
        .await?;
    Ok(d["users"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| u["enabled"] != false)
        .map(|u| Choice {
            extra: opt(&u["email"]),
            ..Choice::new(sid(&u["id"]), u["name"].as_str().unwrap_or(""))
        })
        .collect())
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    let col = columns(a)
        .await?
        .people
        .context("invalid: this board has no people column")?;
    let v = match who {
        Some(w) => {
            let n: i64 = w.id.parse().context("odd monday.com user id")?;
            json!({"personsAndTeams": [{"id": n, "kind": "person"}]})
        }
        None => json!({}),
    };
    change(a, id, &col, v).await
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    let col = columns(a)
        .await?
        .date
        .context("invalid: this board has no date column")?;
    let v = match due {
        Some(d) => json!({"date": d}),
        None => json!({}),
    };
    change(a, id, &col, v).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_map_by_column_type() {
        let cols = cols_of(&json!([
            {"id": "name", "title": "Name", "type": "name"},
            {"id": "prio", "title": "Priority", "type": "status", "settings_str": "{}"},
            {"id": "status", "title": "Status", "type": "status",
             "settings_str": "{\"labels\":{\"0\":\"Working on it\",\"1\":\"Shipped\",\"2\":\"Stuck\"},\"done_colors\":[1]}"},
            {"id": "person", "title": "Owner", "type": "people"},
            {"id": "date4", "title": "Due", "type": "date"},
            {"id": "tags", "title": "Tags", "type": "tags"}]));
        assert_eq!(cols.status.as_deref(), Some("status"));
        assert_eq!(cols.priority.as_deref(), Some("prio"));
        let names: Vec<(&str, bool)> = cols
            .labels
            .iter()
            .map(|l| (l.name.as_str(), l.done))
            .collect();
        assert_eq!(
            names,
            [
                ("Working on it", false),
                ("Shipped", true),
                ("Stuck", false)
            ]
        );
        let v = json!({"id": "123", "name": "Launch page", "url": "https://acme.monday.com/boards/9/pulses/123",
            "updated_at": "2026-12-17T01:00:00Z",
            "column_values": [{"id": "status", "type": "status", "text": "Shipped"},
                {"id": "prio", "type": "status", "text": "High"},
                {"id": "person", "type": "people", "text": "Ken, Mia"},
                {"id": "date4", "type": "date", "text": "2027-01-10"},
                {"id": "tags", "type": "tags", "text": "web"}],
            "updates": [{"id": "u2", "text_body": "later", "creator": {"name": "Mia"}},
                {"id": "u1", "text_body": "earlier", "creator": {"name": "Ken"}}]});
        let it = map_item(&cols, &v);
        assert!(it.done);
        assert_eq!(it.assignees, ["Ken", "Mia"]);
        assert_eq!(it.priority.as_deref(), Some("High"));
        assert_eq!(it.due.as_deref(), Some("2027-01-10"));
        assert_eq!(it.updated, 1_797_469_200_000);
        assert_eq!(it.comments.unwrap()[0].body, "earlier");
    }
}
