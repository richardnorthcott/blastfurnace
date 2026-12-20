// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trello, over REST API 1 (`https://api.trello.com/1`) with an API key and
//! a token, sent in the `Authorization: OAuth oauth_consumer_key=…,
//! oauth_token=…` header rather than the address. Follows one board's
//! cards. A card's status is its list; moving it to another list sets it.
//! Trello has no "finished" list, so a card counts as finished when it is
//! archived, its due date is marked complete, or its list is called Done
//! (or Complete, Completed, Closed, Finished, Shipped, Resolved). Trello
//! can't ask for cards changed since a time, so each sync reads the board's
//! open cards and keeps those active since the last one.

use super::{day_of, done_name, ms_of, opt, sid, Api, Choice, Comment, Item};
use anyhow::Result;
use serde_json::{json, Value};

const FIELDS: &str =
    "fields=name,desc,idList,closed,due,dueComplete,labels,shortUrl,shortLink,dateLastActivity&members=true&member_fields=fullName";

pub fn map_item(lists: &[Choice], v: &Value) -> Item {
    let list = lists
        .iter()
        .find(|l| l.id == sid(&v["idList"]))
        .map(|l| l.name.clone())
        .or_else(|| opt(&v["list"]["name"]))
        .unwrap_or_default();
    Item {
        pm: None,
        group: false,
        id: sid(&v["id"]),
        key: None,
        title: v["name"].as_str().unwrap_or("").to_string(),
        body: v["desc"].as_str().unwrap_or("").trim().to_string(),
        url: v["shortUrl"].as_str().unwrap_or("").to_string(),
        done: v["closed"] == true || v["dueComplete"] == true || done_name(&list),
        status: if v["closed"] == true {
            "Archived".into()
        } else {
            list
        },
        assignees: v["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| opt(&m["fullName"]))
            .collect(),
        priority: None,
        due: v["due"].as_str().and_then(day_of),
        labels: v["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| opt(&l["name"]).or_else(|| opt(&l["color"])))
            .collect(),
        updated: ms_of(v["dateLastActivity"].as_str().unwrap_or("")),
        comments: None,
        ..Item::default()
    }
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let v = a
        .get("/members/me/boards?filter=open&fields=name,shortLink")
        .await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|b| Choice {
            extra: opt(&b["shortLink"]),
            ..Choice::new(sid(&b["id"]), b["name"].as_str().unwrap_or(""))
        })
        .collect())
}

pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    let v = a
        .get(&format!(
            "/boards/{}/lists?filter=open&fields=name",
            a.project
        ))
        .await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let name = l["name"].as_str().unwrap_or("");
            Choice {
                done: done_name(name),
                ..Choice::new(sid(&l["id"]), name)
            }
        })
        .collect())
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let lists = statuses(a).await?;
    let v = a
        .get(&format!("/boards/{}/cards/open?{FIELDS}", a.project))
        .await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|c| map_item(&lists, c))
        .filter(|i| since.is_none_or(|t| i.updated >= t))
        .collect())
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    let v = a
        .get(&format!("/cards/{id}?{FIELDS}&list=true&list_fields=name"))
        .await?;
    Ok(map_item(&[], &v))
}

pub fn map_comments(v: &Value) -> Vec<Comment> {
    let mut out: Vec<Comment> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Comment {
            id: sid(&c["id"]),
            author: opt(&c["memberCreator"]["fullName"]).unwrap_or_else(|| "Someone".into()),
            body: c["data"]["text"].as_str().unwrap_or("").trim().to_string(),
            ..Comment::default()
        })
        .collect();
    // Trello answers newest first.
    out.reverse();
    out
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    let v = a
        .get(&format!("/cards/{id}/actions?filter=commentCard&limit=100"))
        .await?;
    Ok(map_comments(&v))
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let v = a
        .post(
            &format!("/cards/{id}/actions/comments"),
            json!({"text": text}),
        )
        .await?;
    Ok(sid(&v["id"]))
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    a.put(
        &format!("/cards/{id}"),
        json!({"idList": to.id, "closed": false}),
    )
    .await?;
    Ok(())
}

pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let v = a
        .get(&format!(
            "/boards/{}/members?fields=fullName,username",
            a.project
        ))
        .await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|m| Choice {
            extra: opt(&m["username"]),
            ..Choice::new(sid(&m["id"]), m["fullName"].as_str().unwrap_or(""))
        })
        .collect())
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    a.put(
        &format!("/cards/{id}"),
        json!({"idMembers": who.map(|w| w.id.clone()).unwrap_or_default()}),
    )
    .await?;
    Ok(())
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    let due = match due {
        Some(d) => json!(super::iso_of(super::noon_ms(d)?)),
        None => Value::Null,
    };
    a.put(&format!("/cards/{id}"), json!({"due": due})).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_map_to_items() {
        let lists = vec![Choice::new("l1", "Doing"), Choice::new("l2", "Done")];
        let v = json!({"id": "c1", "name": "Print posters", "desc": "A3", "idList": "l1",
            "closed": false, "due": "2027-01-10T12:00:00.000Z", "dueComplete": false,
            "labels": [{"name": "", "color": "red"}, {"name": "Print"}],
            "shortUrl": "https://trello.com/c/abc", "dateLastActivity": "2026-12-17T01:00:00.000Z",
            "members": [{"fullName": "Ken"}]});
        let it = map_item(&lists, &v);
        assert_eq!(it.status, "Doing");
        assert!(!it.done);
        assert_eq!(it.labels, ["red", "Print"]);
        assert_eq!(it.due.as_deref(), Some("2027-01-10"));
        assert_eq!(it.updated, 1_797_469_200_000);
        let mut moved = v.clone();
        moved["idList"] = json!("l2");
        assert!(map_item(&lists, &moved).done);
        let one = map_item(&[], &json!({"id": "c1", "list": {"name": "Done"}}));
        assert!(one.done);
        let cs = map_comments(&json!([
            {"id": "a2", "data": {"text": "second"}, "memberCreator": {"fullName": "Mia"}},
            {"id": "a1", "data": {"text": "first"}, "memberCreator": {"fullName": "Ken"}}]));
        assert_eq!(cs[0].body, "first");
    }
}
