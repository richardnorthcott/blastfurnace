// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linear, over its GraphQL API (`https://api.linear.app/graphql`) with a
//! personal API key in `Authorization` (no `Bearer`). Follows one team's
//! issues; statuses are the team's workflow states, and `completed` or
//! `canceled` ones count as finished.

use super::{ms_of, opt, Api, Choice, Comment, Item};
use anyhow::{Context, Result};
use serde_json::{json, Value};

const ISSUE: &str = "id identifier title description url priority priorityLabel dueDate updatedAt
    state { id name type } assignee { id name displayName }
    labels(first: 20) { nodes { name } }
    comments(first: 25) { nodes { id body user { name displayName } botActor { name } } }";

pub fn map_item(v: &Value) -> Item {
    let ty = v["state"]["type"].as_str().unwrap_or("");
    let who = opt(&v["assignee"]["displayName"]).or_else(|| opt(&v["assignee"]["name"]));
    Item {
        pm: None,
        id: v["id"].as_str().unwrap_or("").to_string(),
        key: opt(&v["identifier"]),
        title: v["title"].as_str().unwrap_or("").to_string(),
        body: v["description"].as_str().unwrap_or("").trim().to_string(),
        url: v["url"].as_str().unwrap_or("").to_string(),
        status: v["state"]["name"].as_str().unwrap_or("").to_string(),
        done: matches!(ty, "completed" | "canceled"),
        assignees: who.into_iter().collect(),
        priority: (v["priority"].as_i64().unwrap_or(0) > 0)
            .then(|| opt(&v["priorityLabel"]))
            .flatten(),
        due: opt(&v["dueDate"]),
        labels: v["labels"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| opt(&l["name"]))
            .collect(),
        updated: ms_of(v["updatedAt"].as_str().unwrap_or("")),
        comments: v["comments"]["nodes"].as_array().map(|cs| {
            cs.iter()
                .map(|c| Comment {
                    id: c["id"].as_str().unwrap_or("").to_string(),
                    author: opt(&c["user"]["displayName"])
                        .or_else(|| opt(&c["user"]["name"]))
                        .or_else(|| opt(&c["botActor"]["name"]))
                        .unwrap_or_else(|| "Someone".into()),
                    body: c["body"].as_str().unwrap_or("").trim().to_string(),
                })
                .collect()
        }),
    }
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let d = a
        .gql(
            "query { teams(first: 100) { nodes { id key name } } }",
            json!({}),
        )
        .await?;
    Ok(d["teams"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| Choice {
            extra: opt(&t["key"]),
            ..Choice::new(
                t["id"].as_str().unwrap_or(""),
                t["name"].as_str().unwrap_or(""),
            )
        })
        .collect())
}

pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    let d = a
        .gql(
            "query($t: String!) { team(id: $t) { states(first: 100) { nodes { id name type position } } } }",
            json!({"t": a.project}),
        )
        .await?;
    let mut v: Vec<Value> = d["team"]["states"]["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    v.sort_by(|x, y| {
        x["position"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&y["position"].as_f64().unwrap_or(0.0))
    });
    Ok(v.iter()
        .map(|s| Choice {
            done: matches!(s["type"].as_str(), Some("completed" | "canceled")),
            ..Choice::new(
                s["id"].as_str().unwrap_or(""),
                s["name"].as_str().unwrap_or(""),
            )
        })
        .collect())
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let q = format!(
        "query($f: IssueFilter, $after: String) {{ issues(first: 25, after: $after, filter: $f, orderBy: updatedAt) {{
            nodes {{ {ISSUE} }} pageInfo {{ hasNextPage endCursor }} }} }}"
    );
    let mut f = json!({"team": {"id": {"eq": a.project}}});
    if let Some(t) = since {
        f["updatedAt"] = json!({"gt": super::iso_of(t)});
    }
    let mut out = vec![];
    let mut after: Option<String> = None;
    // The first sync reads the most recently updated; later ones everything since.
    let pages = if since.is_some() { 40 } else { 8 };
    for _ in 0..pages {
        let d = a.gql(&q, json!({"f": f, "after": after})).await?;
        let page = &d["issues"];
        out.extend(page["nodes"].as_array().into_iter().flatten().map(map_item));
        if page["pageInfo"]["hasNextPage"] != true {
            break;
        }
        after = page["pageInfo"]["endCursor"].as_str().map(str::to_string);
    }
    Ok(out)
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    let d = a
        .gql(
            &format!("query($id: String!) {{ issue(id: $id) {{ {ISSUE} }} }}"),
            json!({"id": id}),
        )
        .await?;
    Ok(map_item(&d["issue"]))
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    Ok(item(a, id).await?.comments.unwrap_or_default())
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let d = a
        .gql(
            "mutation($i: CommentCreateInput!) { commentCreate(input: $i) { success comment { id } } }",
            json!({"i": {"issueId": id, "body": text}}),
        )
        .await?;
    d["commentCreate"]["comment"]["id"]
        .as_str()
        .map(str::to_string)
        .context("Linear didn't make the comment")
}

async fn update(a: &Api, id: &str, input: Value) -> Result<()> {
    let d = a
        .gql(
            "mutation($id: String!, $i: IssueUpdateInput!) { issueUpdate(id: $id, input: $i) { success } }",
            json!({"id": id, "i": input}),
        )
        .await?;
    anyhow::ensure!(
        d["issueUpdate"]["success"] == true,
        "Linear didn't make the change"
    );
    Ok(())
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    update(a, id, json!({"stateId": to.id})).await
}

pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let d = a
        .gql(
            "query($t: String!) { team(id: $t) { members(first: 250) { nodes { id name displayName email active } } } }",
            json!({"t": a.project}),
        )
        .await?;
    Ok(d["team"]["members"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["active"] != false)
        .map(|m| Choice {
            extra: opt(&m["email"]),
            ..Choice::new(
                m["id"].as_str().unwrap_or(""),
                opt(&m["displayName"])
                    .or_else(|| opt(&m["name"]))
                    .unwrap_or_default(),
            )
        })
        .collect())
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    update(a, id, json!({"assigneeId": who.map(|w| w.id.clone())})).await
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    update(a, id, json!({"dueDate": due})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_map_to_items() {
        let v = json!({"id": "uuid-1", "identifier": "ENG-12", "title": "Fix sign-in",
            "description": "It breaks\n", "url": "https://linear.app/acme/issue/ENG-12",
            "priority": 2, "priorityLabel": "High", "dueDate": "2027-01-10",
            "updatedAt": "2026-12-17T01:00:00.000Z",
            "state": {"id": "st-3", "name": "Done", "type": "completed"},
            "assignee": {"id": "u1", "name": "ken", "displayName": "Ken"},
            "labels": {"nodes": [{"name": "Bug"}]},
            "comments": {"nodes": [{"id": "c1", "body": "On it", "user": {"name": "mia", "displayName": "Mia"}},
                {"id": "c2", "body": "Linked", "user": null, "botActor": {"name": "GitHub"}}]}});
        let it = map_item(&v);
        assert_eq!(it.key.as_deref(), Some("ENG-12"));
        assert!(it.done);
        assert_eq!(it.status, "Done");
        assert_eq!(it.assignees, ["Ken"]);
        assert_eq!(it.priority.as_deref(), Some("High"));
        assert_eq!(it.labels, ["Bug"]);
        assert_eq!(it.updated, 1_797_469_200_000);
        let cs = it.comments.unwrap();
        assert_eq!(
            (cs[0].author.as_str(), cs[1].author.as_str()),
            ("Mia", "GitHub")
        );
        let none = map_item(
            &json!({"id": "x", "priority": 0, "priorityLabel": "No priority",
            "state": {"name": "Todo", "type": "unstarted"}}),
        );
        assert_eq!((none.priority, none.done), (None, false));
    }
}
