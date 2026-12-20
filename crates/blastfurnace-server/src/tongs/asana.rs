// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Asana, over REST API 1.0 (`https://app.asana.com/api/1.0`) with a
//! personal access token (Bearer). Follows one project's tasks. Asana has
//! no workflow statuses, so a task's status is its section in the project
//! (the board's column), or Completed; setting a section moves the task
//! there, and Completed completes it. Changes are found with
//! `modified_since`; the first sync reads the open tasks only.

use super::{day_of, iso_of, ms_of, opt, sid, Api, Choice, Comment, Item};
use anyhow::Result;
use serde_json::{json, Value};

const FIELDS: &str = "name,notes,completed,assignee.name,due_on,tags.name,permalink_url,modified_at,memberships.project.gid,memberships.section.name,custom_fields.name,custom_fields.display_value";
const COMPLETED: &str = "completed";

pub fn map_item(project: &str, v: &Value) -> Item {
    let done = v["completed"] == true;
    let section = v["memberships"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["project"]["gid"].as_str() == Some(project))
        .and_then(|m| opt(&m["section"]["name"]))
        .unwrap_or_default();
    let priority = v["custom_fields"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| {
            f["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("priority"))
        })
        .and_then(|f| opt(&f["display_value"]));
    Item {
        pm: None,
        group: false,
        id: sid(&v["gid"]),
        key: None,
        title: v["name"].as_str().unwrap_or("").to_string(),
        body: v["notes"].as_str().unwrap_or("").trim().to_string(),
        url: v["permalink_url"].as_str().unwrap_or("").to_string(),
        status: if done { "Completed".into() } else { section },
        done,
        assignees: opt(&v["assignee"]["name"]).into_iter().collect(),
        priority,
        due: v["due_on"].as_str().and_then(day_of),
        labels: v["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| opt(&t["name"]))
            .collect(),
        updated: ms_of(v["modified_at"].as_str().unwrap_or("")),
        comments: None,
        ..Item::default()
    }
}

/// Every page of a list, by `next_page.offset`.
async fn all(a: &Api, path: &str, pages: usize) -> Result<Vec<Value>> {
    let mut out = vec![];
    let mut offset: Option<String> = None;
    let sep = if path.contains('?') { '&' } else { '?' };
    for _ in 0..pages {
        let mut p = format!("{path}{sep}limit=100");
        if let Some(o) = &offset {
            p.push_str(&format!("&offset={o}"));
        }
        let v = a.get(&p).await?;
        out.extend(v["data"].as_array().cloned().unwrap_or_default());
        match v["next_page"]["offset"].as_str() {
            Some(o) => offset = Some(o.to_string()),
            None => break,
        }
    }
    Ok(out)
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let mut out = vec![];
    for w in all(a, "/workspaces", 2).await? {
        let wname = w["name"].as_str().unwrap_or("");
        let ps = all(
            a,
            &format!("/projects?workspace={}&archived=false", sid(&w["gid"])),
            5,
        )
        .await?;
        out.extend(ps.iter().map(|p| Choice {
            extra: Some(format!("{wname} / {}", p["name"].as_str().unwrap_or(""))),
            ..Choice::new(sid(&p["gid"]), p["name"].as_str().unwrap_or(""))
        }));
    }
    Ok(out)
}

pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    let mut out: Vec<Choice> = all(a, &format!("/projects/{}/sections", a.project), 2)
        .await?
        .iter()
        .map(|s| Choice::new(sid(&s["gid"]), s["name"].as_str().unwrap_or("")))
        .collect();
    out.push(Choice {
        done: true,
        ..Choice::new(COMPLETED, "Completed")
    });
    Ok(out)
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let filter = match since {
        Some(t) => format!("modified_since={}", iso_of(t)),
        None => "completed_since=now".into(),
    };
    let v = all(
        a,
        &format!("/tasks?project={}&{filter}&opt_fields={FIELDS}", a.project),
        if since.is_some() { 20 } else { 3 },
    )
    .await?;
    Ok(v.iter().map(|t| map_item(&a.project, t)).collect())
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    let v = a.get(&format!("/tasks/{id}?opt_fields={FIELDS}")).await?;
    Ok(map_item(&a.project, &v["data"]))
}

pub fn map_comments(v: &[Value]) -> Vec<Comment> {
    v.iter()
        .filter(|s| s["resource_subtype"] == "comment_added" || s["type"] == "comment")
        .map(|s| Comment {
            id: sid(&s["gid"]),
            author: opt(&s["created_by"]["name"]).unwrap_or_else(|| "Someone".into()),
            body: s["text"].as_str().unwrap_or("").trim().to_string(),
            ..Comment::default()
        })
        .collect()
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    let v = all(
        a,
        &format!("/tasks/{id}/stories?opt_fields=type,resource_subtype,text,created_by.name"),
        3,
    )
    .await?;
    Ok(map_comments(&v))
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let v = a
        .post(
            &format!("/tasks/{id}/stories"),
            json!({"data": {"text": text}}),
        )
        .await?;
    Ok(sid(&v["data"]["gid"]))
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    if to.id == COMPLETED {
        a.put(
            &format!("/tasks/{id}"),
            json!({"data": {"completed": true}}),
        )
        .await?;
        return Ok(());
    }
    a.post(
        &format!("/sections/{}/addTask", to.id),
        json!({"data": {"task": id}}),
    )
    .await?;
    a.put(
        &format!("/tasks/{id}"),
        json!({"data": {"completed": false}}),
    )
    .await?;
    Ok(())
}

pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let p = a
        .get(&format!("/projects/{}?opt_fields=workspace.gid", a.project))
        .await?;
    let w = sid(&p["data"]["workspace"]["gid"]);
    Ok(
        all(a, &format!("/users?workspace={w}&opt_fields=name,email"), 5)
            .await?
            .iter()
            .map(|u| Choice {
                extra: opt(&u["email"]),
                ..Choice::new(sid(&u["gid"]), u["name"].as_str().unwrap_or(""))
            })
            .collect(),
    )
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    a.put(
        &format!("/tasks/{id}"),
        json!({"data": {"assignee": who.map(|w| w.id.clone())}}),
    )
    .await?;
    Ok(())
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    a.put(&format!("/tasks/{id}"), json!({"data": {"due_on": due}}))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_map_to_items() {
        let v = json!({"gid": "1201", "name": "Draft the brief", "notes": "For the spring launch",
            "completed": false, "assignee": {"name": "Ken"}, "due_on": "2027-01-10",
            "tags": [{"name": "launch"}], "permalink_url": "https://app.asana.com/0/9/1201",
            "modified_at": "2026-12-17T01:00:00.000Z",
            "memberships": [{"project": {"gid": "8"}, "section": {"name": "Elsewhere"}},
                {"project": {"gid": "9"}, "section": {"name": "Doing"}}],
            "custom_fields": [{"name": "Priority", "display_value": "High"}]});
        let it = map_item("9", &v);
        assert_eq!(it.status, "Doing");
        assert_eq!(it.priority.as_deref(), Some("High"));
        assert_eq!(it.labels, ["launch"]);
        assert_eq!(it.updated, 1_797_469_200_000);
        let done = map_item("9", &json!({"gid": "1", "completed": true}));
        assert_eq!((done.status.as_str(), done.done), ("Completed", true));
        let cs = map_comments(&[
            json!({"gid": "5", "resource_subtype": "assigned", "text": "assigned to you"}),
            json!({"gid": "6", "resource_subtype": "comment_added", "text": "Looks good", "created_by": {"name": "Mia"}}),
        ]);
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].author, "Mia");
    }
}
