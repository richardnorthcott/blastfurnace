// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ClickUp, over REST API v2 (`https://api.clickup.com/api/v2`) with a
//! personal token (`pk_…`) in `Authorization`. Follows one list's tasks
//! (and subtasks). Statuses are the list's own; `closed` and `done` types
//! count as finished. Changes are found with `date_updated_gt`; the first
//! sync reads the open tasks only.

use super::{noon_ms, opt, sid, Api, Choice, Comment, Item};
use anyhow::Result;
use serde_json::{json, Value};

fn day_of_ms(v: &Value) -> Option<String> {
    let ms: i64 = sid(v).parse().ok()?;
    Some(
        chrono::DateTime::from_timestamp_millis(ms)?
            .format("%Y-%m-%d")
            .to_string(),
    )
}

pub fn map_item(v: &Value) -> Item {
    let ty = v["status"]["type"].as_str().unwrap_or("");
    Item {
        pm: None,
        id: sid(&v["id"]),
        key: opt(&v["custom_id"]),
        title: v["name"].as_str().unwrap_or("").to_string(),
        body: opt(&v["text_content"])
            .or_else(|| opt(&v["description"]))
            .unwrap_or_default(),
        url: v["url"].as_str().unwrap_or("").to_string(),
        status: v["status"]["status"].as_str().unwrap_or("").to_string(),
        done: matches!(ty, "closed" | "done"),
        assignees: v["assignees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| opt(&u["username"]).or_else(|| opt(&u["email"])))
            .collect(),
        priority: opt(&v["priority"]["priority"]).map(|p| {
            let mut c = p.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }),
        due: day_of_ms(&v["due_date"]),
        labels: v["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| opt(&t["name"]))
            .collect(),
        updated: sid(&v["date_updated"]).parse().unwrap_or(0),
        comments: None,
    }
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let mut out = vec![];
    let list = |l: &Value, path: &str| Choice {
        extra: Some(format!("{path} / {}", l["name"].as_str().unwrap_or(""))),
        ..Choice::new(sid(&l["id"]), l["name"].as_str().unwrap_or(""))
    };
    let teams = a.get("/team").await?;
    for t in teams["teams"].as_array().into_iter().flatten() {
        let spaces = a
            .get(&format!("/team/{}/space?archived=false", sid(&t["id"])))
            .await?;
        for s in spaces["spaces"].as_array().into_iter().flatten() {
            let sname = s["name"].as_str().unwrap_or("");
            let sidv = sid(&s["id"]);
            let loose = a.get(&format!("/space/{sidv}/list?archived=false")).await?;
            out.extend(
                loose["lists"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| list(l, sname)),
            );
            let folders = a
                .get(&format!("/space/{sidv}/folder?archived=false"))
                .await?;
            for f in folders["folders"].as_array().into_iter().flatten() {
                let path = format!("{sname} / {}", f["name"].as_str().unwrap_or(""));
                out.extend(
                    f["lists"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|l| list(l, &path)),
                );
            }
        }
    }
    Ok(out)
}

pub fn map_statuses(v: &Value) -> Vec<Choice> {
    let mut s: Vec<Value> = v["statuses"].as_array().cloned().unwrap_or_default();
    s.sort_by_key(|x| x["orderindex"].as_i64().unwrap_or(0));
    s.iter()
        .map(|x| {
            let name = x["status"].as_str().unwrap_or("");
            Choice {
                done: matches!(x["type"].as_str(), Some("closed" | "done")),
                ..Choice::new(name, name)
            }
        })
        .collect()
}

pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    Ok(map_statuses(&a.get(&format!("/list/{}", a.project)).await?))
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let filter = match since {
        Some(t) => format!("include_closed=true&date_updated_gt={t}"),
        None => "include_closed=false".into(),
    };
    let mut out = vec![];
    for page in 0..if since.is_some() { 20 } else { 3 } {
        let v = a
            .get(&format!(
                "/list/{}/task?{filter}&subtasks=true&order_by=updated&page={page}",
                a.project
            ))
            .await?;
        let tasks = v["tasks"].as_array().cloned().unwrap_or_default();
        out.extend(tasks.iter().map(map_item));
        if tasks.is_empty() || v["last_page"] != false {
            break;
        }
    }
    Ok(out)
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    Ok(map_item(&a.get(&format!("/task/{id}")).await?))
}

pub fn map_comments(v: &Value) -> Vec<Comment> {
    let mut out: Vec<Comment> = v["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Comment {
            id: sid(&c["id"]),
            author: opt(&c["user"]["username"]).unwrap_or_else(|| "Someone".into()),
            body: c["comment_text"].as_str().unwrap_or("").trim().to_string(),
        })
        .collect();
    // ClickUp answers newest first.
    out.reverse();
    out
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    Ok(map_comments(&a.get(&format!("/task/{id}/comment")).await?))
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let v = a
        .post(
            &format!("/task/{id}/comment"),
            json!({"comment_text": text, "notify_all": false}),
        )
        .await?;
    Ok(sid(&v["id"]))
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    a.put(&format!("/task/{id}"), json!({"status": to.name}))
        .await?;
    Ok(())
}

pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let v = a.get(&format!("/list/{}/member", a.project)).await?;
    Ok(v["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| Choice {
            extra: opt(&m["email"]),
            ..Choice::new(
                sid(&m["id"]),
                opt(&m["username"]).unwrap_or_else(|| sid(&m["email"])),
            )
        })
        .collect())
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    let t = a.get(&format!("/task/{id}")).await?;
    let old: Vec<Value> = t["assignees"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| u["id"].clone())
        .filter(|u| who.is_none_or(|w| sid(u) != w.id))
        .collect();
    let add: Vec<Value> = who
        .map(|w| w.id.parse::<i64>().map(|n| json!(n)).unwrap_or(json!(w.id)))
        .into_iter()
        .collect();
    a.put(
        &format!("/task/{id}"),
        json!({"assignees": {"add": add, "rem": old}}),
    )
    .await?;
    Ok(())
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    let body = match due {
        Some(d) => json!({"due_date": noon_ms(d)?, "due_date_time": false}),
        None => json!({"due_date": null}),
    };
    a.put(&format!("/task/{id}"), body).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_map_to_items() {
        let v = json!({"id": "86abc", "custom_id": null, "name": "Write release notes",
            "text_content": "For 1.0", "url": "https://app.clickup.com/t/86abc",
            "status": {"status": "in review", "type": "custom"},
            "assignees": [{"id": 7, "username": "Ken"}], "priority": {"priority": "urgent"},
            "due_date": "1799582400000", "tags": [{"name": "docs"}], "date_updated": "1797469200000"});
        let it = map_item(&v);
        assert_eq!(it.status, "in review");
        assert!(!it.done);
        assert_eq!(it.priority.as_deref(), Some("Urgent"));
        assert_eq!(it.due.as_deref(), Some("2027-01-10"));
        assert_eq!(it.updated, 1_797_469_200_000);
        let st = map_statuses(&json!({"statuses": [
            {"status": "complete", "type": "closed", "orderindex": 2},
            {"status": "to do", "type": "open", "orderindex": 0}]}));
        assert_eq!((st[0].name.as_str(), st[1].done), ("to do", true));
        let cs = map_comments(&json!({"comments": [
            {"id": "2", "comment_text": "b", "user": {"username": "Mia"}},
            {"id": "1", "comment_text": "a", "user": {"username": "Ken"}}]}));
        assert_eq!(cs[0].body, "a");
    }
}
