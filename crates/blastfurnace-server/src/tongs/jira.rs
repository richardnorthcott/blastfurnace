// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jira Cloud, over REST API v3 at `https://<site>.atlassian.net` with an
//! account's email and API token (Basic auth). Follows one project; changes
//! are found with the enhanced JQL search (`POST /rest/api/3/search/jql`,
//! `updated >= -Nm`, which doesn't depend on anyone's time zone). Statuses
//! in the `done` category count as finished; a status is set through the
//! workflow transition that leads to it. Descriptions and comments are
//! Atlassian Document Format, read and written as plain paragraphs.
//!
//! Each issue's sprint, epic (its parent, or the older Epic Link field),
//! custom fields and status category also come along ([`Pm`]), so the
//! issue becomes a task in the space's sprints, under its epic, with the
//! space's own fields and statuses. Which custom field is the sprint and
//! what type each one has comes from `GET /rest/api/3/field`.

use super::{
    day_of, ms_of, now_ms, opt, sid, Api, Choice, Comment, Item, Pm, PmField, PmParent, PmSprint,
    PmVersion,
};
use anyhow::{Context, Result};
use blastfurnace_proto::projects::FieldType;
use serde_json::{json, Value};

const FIELDS: [&str; 12] = [
    "issuetype",
    "parent",
    "summary",
    "description",
    "status",
    "assignee",
    "priority",
    "duedate",
    "labels",
    "updated",
    "project",
    "fixVersions",
];

/// Plain text from an Atlassian Document Format node.
pub fn adf_text(v: &Value) -> String {
    fn walk(v: &Value, out: &mut String) {
        let before = out.len();
        match v["type"].as_str() {
            Some("text") => out.push_str(v["text"].as_str().unwrap_or("")),
            Some("hardBreak") => out.push('\n'),
            Some("mention") => out.push_str(v["attrs"]["text"].as_str().unwrap_or("")),
            Some("emoji") => out.push_str(v["attrs"]["text"].as_str().unwrap_or("")),
            Some("inlineCard") => out.push_str(v["attrs"]["url"].as_str().unwrap_or("")),
            _ => {}
        }
        for c in v["content"].as_array().into_iter().flatten() {
            walk(c, out);
        }
        if matches!(
            v["type"].as_str(),
            Some("paragraph" | "heading" | "listItem" | "codeBlock" | "blockquote" | "rule")
        ) && (out.len() == before || !out.ends_with('\n'))
        {
            out.push('\n');
        }
    }
    if let Some(s) = v.as_str() {
        return s.trim().to_string();
    }
    let mut out = String::new();
    walk(v, &mut out);
    out.trim().to_string()
}

/// A document of one paragraph per line.
pub fn adf_of(text: &str) -> Value {
    let content: Vec<Value> = text
        .lines()
        .map(|l| {
            if l.is_empty() {
                json!({"type": "paragraph", "content": []})
            } else {
                json!({"type": "paragraph", "content": [{"type": "text", "text": l}]})
            }
        })
        .collect();
    json!({"type": "doc", "version": 1, "content": content})
}

/// What the site's custom fields are: which is the sprint, which the old
/// Epic Link, and the type of the others we can keep.
#[derive(Debug, Clone, Default)]
pub struct Fields {
    pub sprint: Option<String>,
    pub epic_link: Option<String>,
    /// (field id, name, type)
    pub custom: Vec<(String, String, FieldType)>,
}

impl Fields {
    /// Reads `GET /rest/api/3/field`'s answer.
    pub fn parse(v: &Value) -> Fields {
        let mut out = Fields::default();
        for f in v.as_array().into_iter().flatten() {
            if f["custom"] != true {
                continue;
            }
            let id = sid(&f["id"]);
            let name = f["name"].as_str().unwrap_or("").to_string();
            let sch = &f["schema"];
            let custom = sch["custom"].as_str().unwrap_or("");
            if custom.ends_with(":gh-sprint") {
                out.sprint = Some(id);
                continue;
            }
            if custom.ends_with(":gh-epic-link") {
                out.epic_link = Some(id);
                continue;
            }
            if custom.contains(":gh-") {
                continue;
            }
            let ty = match (sch["type"].as_str(), sch["items"].as_str()) {
                _ if custom.ends_with(":url") => FieldType::Url,
                (Some("number"), _) => FieldType::Number,
                (Some("date" | "datetime"), _) => FieldType::Date,
                (Some("option"), _) => FieldType::Select,
                (Some("array"), Some("option")) => FieldType::Multi,
                (Some("string"), _) => FieldType::Text,
                // People are named, not members here.
                (Some("user"), _) => FieldType::Text,
                _ => continue,
            };
            if out.custom.len() < 40 {
                out.custom.push((id, name, ty));
            }
        }
        out
    }

    fn ids(&self) -> Vec<String> {
        self.sprint
            .iter()
            .chain(self.epic_link.iter())
            .cloned()
            .chain(self.custom.iter().map(|c| c.0.clone()))
            .collect()
    }
}

/// The site's fields; none when Jira won't say (old permissions, a stand-in).
async fn fields_of(a: &Api) -> Fields {
    match a.get("/rest/api/3/field").await {
        Ok(v) => Fields::parse(&v),
        Err(_) => Fields::default(),
    }
}

/// The sprint an issue is in now: an active one, else a future one, else
/// the last it was in.
fn sprint_of(v: &Value) -> Option<PmSprint> {
    let all: Vec<&Value> = v.as_array().into_iter().flatten().collect();
    let pick = all
        .iter()
        .find(|s| s["state"] == "active")
        .or_else(|| all.iter().find(|s| s["state"] == "future"))
        .or_else(|| all.last())?;
    let when = |k: &str| pick[k].as_str().map(ms_of).filter(|t| *t > 0);
    Some(PmSprint {
        id: sid(&pick["id"]),
        name: pick["name"].as_str().unwrap_or("").to_string(),
        state: pick["state"].as_str().unwrap_or("").to_lowercase(),
        start: when("startDate"),
        end: when("endDate"),
        goal: pick["goal"].as_str().unwrap_or("").to_string(),
        alias: None,
    })
    .filter(|s| !s.id.is_empty())
}

fn map_version(v: &Value) -> Option<PmVersion> {
    Some(PmVersion {
        id: Some(sid(&v["id"])).filter(|x| !x.is_empty())?,
        name: opt(&v["name"])?,
        note: v["description"].as_str().unwrap_or("").to_string(),
        target: v["releaseDate"]
            .as_str()
            .and_then(|d| super::noon_ms(d).ok()),
        released: v["released"] == true,
        archived: v["archived"] == true,
        epic: None,
    })
}

/// The version an issue is for. Jira's may name several: the earliest one
/// not out yet, else the last that is.
fn version_of(v: &Value) -> Option<PmVersion> {
    let mut all: Vec<PmVersion> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(map_version)
        .filter(|v| !v.archived)
        .collect();
    all.sort_by_key(|v| blastfurnace_proto::projects::version_order(&v.name, v.target, &v.id));
    match all.iter().position(|v| !v.released) {
        Some(at) => Some(all.swap_remove(at)),
        None => all.pop(),
    }
}

/// The project's versions, to follow a rename or a release: Jira doesn't
/// call a version's issues updated then. None when Jira won't say.
pub async fn versions(a: &Api) -> Vec<PmVersion> {
    match a
        .get(&format!("/rest/api/3/project/{}/versions", a.project))
        .await
    {
        Ok(v) => v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(map_version)
            .collect(),
        Err(_) => vec![],
    }
}

fn value_of(v: &Value, ty: FieldType) -> Option<Value> {
    let s = |x: &Value| x.as_str().map(|t| Value::String(t.to_string()));
    match ty {
        FieldType::Number => v.as_f64().filter(|n| n.is_finite()).map(|_| v.clone()),
        FieldType::Date => v
            .as_str()
            .and_then(|d| d.get(..10))
            .filter(|d| blastfurnace_proto::projects::is_day(d))
            .map(|d| Value::String(d.into())),
        FieldType::Select => s(&v["value"]),
        FieldType::Multi => {
            let vals: Vec<Value> = v
                .as_array()?
                .iter()
                .filter_map(|o| s(&o["value"]))
                .collect();
            (!vals.is_empty()).then_some(Value::Array(vals))
        }
        FieldType::Text => s(v)
            .or_else(|| s(&v["displayName"]))
            .filter(|t| t.as_str().is_some_and(|x| !x.is_empty() && x.len() <= 2000)),
        FieldType::Url => s(v),
        FieldType::Person => None,
    }
}

fn pm_of(f: &Value, meta: &Fields) -> Pm {
    let st = &f["status"];
    let category = match st["statusCategory"]["key"].as_str() {
        Some("done") => "done",
        Some("indeterminate") => "doing",
        _ => "todo",
    };
    let parent = match &f["parent"] {
        p if p.is_object() => Some(sid(&p["id"])).filter(|x| !x.is_empty()),
        _ => None,
    }
    .or_else(|| {
        // The older Epic Link holds the epic's key; its issue id isn't
        // known here, so it's matched by key when the epic was followed.
        meta.epic_link
            .as_ref()
            .and_then(|k| f[k].as_str())
            .map(|key| format!("key:{key}"))
    });
    Pm {
        epic: f["issuetype"]["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case("epic"))
            || f["issuetype"]["hierarchyLevel"] == 1,
        parents: parent
            .map(|id| PmParent { id, field: None })
            .into_iter()
            .collect(),
        sprint: meta.sprint.as_ref().and_then(|k| sprint_of(&f[k])),
        version: version_of(&f["fixVersions"]),
        status_id: sid(&st["id"]),
        status_name: st["name"].as_str().unwrap_or("").to_string(),
        category: category.into(),
        fields: meta
            .custom
            .iter()
            .filter_map(|(id, name, ty)| {
                value_of(&f[id], *ty).map(|value| PmField {
                    id: id.clone(),
                    name: name.clone(),
                    ty: *ty,
                    value,
                })
            })
            .collect(),
        ..Pm::default()
    }
}

pub fn map_item_with(base: &str, v: &Value, meta: &Fields) -> Item {
    let f = &v["fields"];
    let key = opt(&v["key"]);
    Item {
        pm: Some(Box::new(pm_of(f, meta))),
        id: sid(&v["id"]),
        url: key
            .as_deref()
            .map(|k| format!("{base}/browse/{k}"))
            .unwrap_or_default(),
        key,
        title: f["summary"].as_str().unwrap_or("").to_string(),
        body: adf_text(&f["description"]),
        status: f["status"]["name"].as_str().unwrap_or("").to_string(),
        done: f["status"]["statusCategory"]["key"] == "done",
        assignees: opt(&f["assignee"]["displayName"]).into_iter().collect(),
        priority: opt(&f["priority"]["name"]),
        due: f["duedate"].as_str().and_then(day_of),
        labels: f["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(opt)
            .collect(),
        updated: ms_of(f["updated"].as_str().unwrap_or("")),
        ..Item::default()
    }
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let mut out = vec![];
    let mut at = 0;
    for _ in 0..10 {
        let v = a
            .get(&format!(
                "/rest/api/3/project/search?maxResults=50&startAt={at}"
            ))
            .await?;
        let vals = v["values"].as_array().cloned().unwrap_or_default();
        at += vals.len();
        out.extend(vals.iter().map(|p| Choice {
            extra: opt(&p["key"]),
            ..Choice::new(sid(&p["id"]), p["name"].as_str().unwrap_or(""))
        }));
        if vals.is_empty() || v["isLast"] != false {
            break;
        }
    }
    Ok(out)
}

fn status_choice(s: &Value) -> Choice {
    Choice {
        done: s["statusCategory"]["key"] == "done",
        ..Choice::new(sid(&s["id"]), s["name"].as_str().unwrap_or(""))
    }
}

/// Every status the project's issue types use.
pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    let v = a
        .get(&format!("/rest/api/3/project/{}/statuses", a.project))
        .await?;
    let mut out: Vec<Choice> = vec![];
    for t in v.as_array().into_iter().flatten() {
        for s in t["statuses"].as_array().into_iter().flatten() {
            let c = status_choice(s);
            if !out.iter().any(|o| o.id == c.id) {
                out.push(c);
            }
        }
    }
    Ok(out)
}

/// The statuses an issue's workflow lets it move to now, with the
/// transition's id in `extra`.
pub async fn transitions(a: &Api, id: &str) -> Result<Vec<Choice>> {
    let v = a
        .get(&format!("/rest/api/3/issue/{id}/transitions"))
        .await?;
    Ok(v["transitions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| Choice {
            extra: Some(sid(&t["id"])),
            ..status_choice(&t["to"])
        })
        .collect())
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let mut jql = format!("project = {}", a.project);
    if let Some(t) = since {
        let mins = ((now_ms() - t).max(0) / 60_000) + 1;
        jql.push_str(&format!(" AND updated >= -{mins}m"));
    }
    jql.push_str(" ORDER BY updated DESC");
    let meta = fields_of(a).await;
    let mut wanted: Vec<String> = FIELDS.iter().map(|f| f.to_string()).collect();
    wanted.extend(meta.ids());
    let mut out = vec![];
    let mut next: Option<String> = None;
    let pages = if since.is_some() { 20 } else { 2 };
    for _ in 0..pages {
        let mut body = json!({"jql": jql, "fields": wanted, "maxResults": 100});
        if let Some(n) = &next {
            body["nextPageToken"] = json!(n);
        }
        let v = a.post("/rest/api/3/search/jql", body).await?;
        out.extend(
            v["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| map_item_with(&a.base, i, &meta)),
        );
        match v["nextPageToken"].as_str() {
            Some(n) if v["isLast"] != true && next.as_deref() != Some(n) => {
                next = Some(n.to_string())
            }
            _ => break,
        }
    }
    Ok(out)
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    // With the custom fields, or the task would lose its sprint until the
    // next sync.
    let meta = fields_of(a).await;
    let mut wanted: Vec<String> = FIELDS.iter().map(|f| f.to_string()).collect();
    wanted.extend(meta.ids());
    let v = a
        .get(&format!(
            "/rest/api/3/issue/{id}?fields={}",
            wanted.join(",")
        ))
        .await?;
    Ok(map_item_with(&a.base, &v, &meta))
}

pub fn map_comments(v: &Value) -> Vec<Comment> {
    v["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Comment {
            id: sid(&c["id"]),
            author: opt(&c["author"]["displayName"]).unwrap_or_else(|| "Someone".into()),
            body: adf_text(&c["body"]),
            ..Comment::default()
        })
        .collect()
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    let v = a
        .get(&format!(
            "/rest/api/3/issue/{id}/comment?orderBy=created&maxResults=100"
        ))
        .await?;
    Ok(map_comments(&v))
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let v = a
        .post(
            &format!("/rest/api/3/issue/{id}/comment"),
            json!({"body": adf_of(text)}),
        )
        .await?;
    let id = sid(&v["id"]);
    anyhow::ensure!(!id.is_empty(), "Jira didn't make the comment");
    Ok(id)
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    let t = match &to.extra {
        Some(t) => t.clone(),
        None => transitions(a, id)
            .await?
            .into_iter()
            .find(|t| t.id == to.id)
            .and_then(|t| t.extra)
            .with_context(|| {
                format!(
                    "invalid: Jira's workflow can't move this issue to {}",
                    to.name
                )
            })?,
    };
    a.post(
        &format!("/rest/api/3/issue/{id}/transitions"),
        json!({"transition": {"id": t}}),
    )
    .await?;
    Ok(())
}

pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let v = a
        .get(&format!(
            "/rest/api/3/user/assignable/search?project={}&maxResults=200",
            a.project
        ))
        .await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter(|u| u["active"] != false)
        .map(|u| Choice {
            extra: opt(&u["emailAddress"]),
            ..Choice::new(
                sid(&u["accountId"]),
                u["displayName"].as_str().unwrap_or(""),
            )
        })
        .collect())
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    a.put(
        &format!("/rest/api/3/issue/{id}/assignee"),
        json!({"accountId": who.map(|w| w.id.clone())}),
    )
    .await?;
    Ok(())
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    a.put(
        &format!("/rest/api/3/issue/{id}"),
        json!({"fields": {"duedate": due}}),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_and_documents_map() {
        let v = json!({"id": "10042", "key": "OPS-7", "fields": {
            "summary": "Renew the certificate",
            "description": {"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "Before "}, {"type": "text", "text": "Friday"}]},
                {"type": "bulletList", "content": [{"type": "listItem", "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "api"}]}]}]}]},
            "status": {"id": "3", "name": "In Progress", "statusCategory": {"key": "indeterminate"}},
            "assignee": {"accountId": "a1", "displayName": "Ken"},
            "priority": {"name": "High"}, "duedate": "2027-01-10", "labels": ["infra"],
            "updated": "2026-12-17T01:00:00.000+0000"}});
        let it = map_item_with("https://acme.atlassian.net", &v, &Fields::default());
        assert_eq!(it.id, "10042");
        assert_eq!(it.url, "https://acme.atlassian.net/browse/OPS-7");
        assert_eq!(it.body, "Before Friday\napi");
        assert!(!it.done);
        assert_eq!(it.assignees, ["Ken"]);
        assert_eq!(it.due.as_deref(), Some("2027-01-10"));
        assert_eq!(it.updated, 1_797_469_200_000);
        let doc = adf_of("one\n\ntwo");
        assert_eq!(adf_text(&doc), "one\n\ntwo");
        let cs = map_comments(
            &json!({"comments": [{"id": "9", "author": {"displayName": "Mia"},
            "body": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Done"}]}]}}]}),
        );
        assert_eq!((cs[0].id.as_str(), cs[0].body.as_str()), ("9", "Done"));
    }
}
