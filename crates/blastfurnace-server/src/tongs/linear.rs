// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linear, over its GraphQL API (`https://api.linear.app/graphql`) with a
//! personal API key in `Authorization` (no `Bearer`). Follows one team's
//! issues; statuses are the team's workflow states, and `completed`,
//! `canceled` or `duplicate` ones count as finished.
//!
//! Each issue's cycle, project, parent issue, estimate and workflow state
//! come along ([`Pm`]). A project isn't an issue, so it is an [`Item`] of
//! its own (a `group`), read by [`projects_of`]. Linear doesn't call an
//! issue updated when its cycle or project is renamed or finished, so what
//! changed in those is asked for too.
//!
//! One query may cost 10,000 points: 0.1 a field, 1 an object, times the
//! page size of every list it is in. A page of issues here costs about
//! 4,000, so lists inside an issue are short and read on when they go on.

use super::{
    ms_of, opt, Api, Choice, Comment, Item, Pm, PmField, PmParent, PmSprint, PmVersion, GROUP,
};
use anyhow::{Context, Result};
use blastfurnace_proto::projects::FieldType;
use serde_json::{json, Value};
use std::collections::HashSet;

const COMMENT: &str = "id body createdAt user { name displayName } botActor { name }";
const CYCLE: &str = "id number name description startsAt endsAt completedAt team { name }";
const MILESTONE: &str = "id name description targetDate status project { id }";
const PAGE: &str = "pageInfo { hasNextPage endCursor }";

/// Pages of 25 issues one sync reads, at most (10,000 issues).
const ISSUE_PAGES: usize = 400;

fn issue_fields() -> String {
    format!(
        "id identifier title description url priority priorityLabel dueDate updatedAt estimate
    state {{ id name type }} assignee {{ id name displayName }}
    cycle {{ {CYCLE} }} project {{ id name }} parent {{ id identifier }}
    projectMilestone {{ {MILESTONE} }}
    labels(first: 50) {{ nodes {{ name }} }}
    comments(first: 25) {{ nodes {{ {COMMENT} }} {PAGE} }}"
    )
}

/// A workflow state's or project status's type, as one of our categories.
fn category(ty: &str) -> &'static str {
    match ty {
        "started" => "doing",
        "completed" => "done",
        "canceled" | "duplicate" => "cancelled",
        // triage, backlog, unstarted; a project's planned and paused.
        _ => "todo",
    }
}

fn finished(category: &str) -> bool {
    matches!(category, "done" | "cancelled")
}

/// What a file's cycle, which has no id, is called: `cycle:engineering:5`.
pub(crate) fn cycle_alias(team: &str, number: &str) -> String {
    format!("cycle:{}:{number}", team.trim().to_lowercase())
}

/// The fields an issue's estimate, project and parent issue go in.
/// Estimates are points on the team's own scale, never a time.
pub(crate) fn estimate(points: Value) -> PmField {
    PmField {
        id: "estimate".into(),
        name: "Estimate (points)".into(),
        ty: FieldType::Number,
        value: points,
    }
}

fn text(id: &str, name: &str, value: &str) -> PmField {
    PmField {
        id: id.into(),
        name: name.into(),
        ty: FieldType::Text,
        value: Value::String(value.into()),
    }
}

pub(crate) fn in_parent(id: &str, key: &str) -> PmParent {
    PmParent {
        id: id.into(),
        field: Some(text("parent", "Parent issue", key)),
    }
}

pub(crate) fn in_project(id: &str, name: &str) -> PmParent {
    PmParent {
        id: format!("{GROUP}{id}"),
        field: Some(text("project", "Project", name)),
    }
}

fn map_cycle(v: &Value) -> Option<PmSprint> {
    let when = |k: &str| v[k].as_str().map(ms_of).filter(|t| *t > 0);
    let number = v["number"].as_f64().map(|n| n.to_string());
    Some(PmSprint {
        id: opt(&v["id"])?,
        alias: number
            .as_deref()
            .zip(v["team"]["name"].as_str())
            .map(|(n, t)| cycle_alias(t, n)),
        name: opt(&v["name"])
            .or(number.map(|n| format!("Cycle {n}")))
            .unwrap_or_else(|| "Cycle".into()),
        state: if v["completedAt"].is_string() {
            "closed"
        } else {
            "open"
        }
        .into(),
        start: when("startsAt"),
        end: when("endsAt"),
        goal: v["description"].as_str().unwrap_or("").to_string(),
    })
}

/// A project's milestone: a version of the epic the project is here.
fn map_milestone(v: &Value) -> Option<PmVersion> {
    Some(PmVersion {
        id: opt(&v["id"])?,
        name: opt(&v["name"])?,
        note: v["description"].as_str().unwrap_or("").to_string(),
        target: v["targetDate"]
            .as_str()
            .and_then(|d| super::noon_ms(d).ok()),
        released: v["status"] == "done",
        archived: false,
        epic: opt(&v["project"]["id"]).map(|p| format!("{GROUP}{p}")),
    })
}

fn pm_of(v: &Value) -> Pm {
    // The parent issue is the closer of the two, and usually in the same
    // project; the project is the parent of an issue at the top.
    let parent = opt(&v["parent"]["id"])
        .map(|id| in_parent(&id, v["parent"]["identifier"].as_str().unwrap_or("")));
    let project = opt(&v["project"]["id"])
        .map(|id| in_project(&id, v["project"]["name"].as_str().unwrap_or("")));
    Pm {
        epic: false,
        parents: parent.into_iter().chain(project).collect(),
        sprint: map_cycle(&v["cycle"]),
        version: map_milestone(&v["projectMilestone"]),
        status_id: v["state"]["id"].as_str().unwrap_or("").to_string(),
        status_name: v["state"]["name"].as_str().unwrap_or("").to_string(),
        category: category(v["state"]["type"].as_str().unwrap_or("")).into(),
        fields: v["estimate"]
            .is_number()
            .then(|| estimate(v["estimate"].clone()))
            .into_iter()
            .collect(),
        ..Pm::default()
    }
}

fn map_comments(nodes: &[Value]) -> Vec<Comment> {
    nodes
        .iter()
        .map(|c| Comment {
            id: c["id"].as_str().unwrap_or("").to_string(),
            author: opt(&c["user"]["displayName"])
                .or_else(|| opt(&c["user"]["name"]))
                .or_else(|| opt(&c["botActor"]["name"]))
                .unwrap_or_else(|| "Someone".into()),
            body: c["body"].as_str().unwrap_or("").trim().to_string(),
            ..Comment::default()
        })
        .collect()
}

pub fn map_item(v: &Value) -> Item {
    let who = opt(&v["assignee"]["displayName"]).or_else(|| opt(&v["assignee"]["name"]));
    let pm = pm_of(v);
    Item {
        id: v["id"].as_str().unwrap_or("").to_string(),
        key: opt(&v["identifier"]),
        title: v["title"].as_str().unwrap_or("").to_string(),
        body: v["description"].as_str().unwrap_or("").trim().to_string(),
        url: v["url"].as_str().unwrap_or("").to_string(),
        status: pm.status_name.clone(),
        done: finished(&pm.category),
        assignees: who.into_iter().collect(),
        priority: (v["priority"].as_f64().unwrap_or(0.0) > 0.0)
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
        comments: v["comments"]["nodes"].as_array().map(|c| map_comments(c)),
        pm: Some(Box::new(pm)),
        group: false,
        ..Item::default()
    }
}

/// A project as the epic its issues belong to. Its status's name is on the
/// card and its type is the task's status: project statuses are the whole
/// workspace's, not among those its issues can have.
fn map_project(v: &Value) -> Item {
    let mut cat = category(v["status"]["type"].as_str().unwrap_or(""));
    let trashed = v["trashed"] == true;
    // Deleted, or put away unfinished.
    if trashed || (v["archivedAt"].is_string() && cat != "done") {
        cat = "cancelled";
    }
    let lead = opt(&v["lead"]["displayName"]).or_else(|| opt(&v["lead"]["name"]));
    let body: Vec<String> = [&v["description"], &v["content"]]
        .into_iter()
        .filter_map(opt)
        .collect();
    Item {
        id: format!("{GROUP}{}", v["id"].as_str().unwrap_or("")),
        title: v["name"].as_str().unwrap_or("").to_string(),
        body: body.join("\n\n"),
        url: v["url"].as_str().unwrap_or("").to_string(),
        status: if trashed {
            "Deleted".into()
        } else {
            v["status"]["name"].as_str().unwrap_or("").to_string()
        },
        done: finished(cat),
        assignees: lead.into_iter().collect(),
        due: opt(&v["targetDate"]),
        updated: ms_of(v["updatedAt"].as_str().unwrap_or("")),
        comments: Some(vec![]),
        pm: Some(Box::new(Pm {
            epic: true,
            category: cat.into(),
            ..Pm::default()
        })),
        group: true,
        ..Item::default()
    }
}

/// The rows of a list, page by page. `q` takes `$after`; `at` is the list's
/// place in the answer.
async fn all(a: &Api, q: &str, mut vars: Value, at: &str, pages: usize) -> Result<Vec<Value>> {
    let mut out = vec![];
    for _ in 0..pages {
        let d = a.gql(q, vars.clone()).await?;
        let page = d.pointer(at).unwrap_or(&Value::Null);
        out.extend(page["nodes"].as_array().cloned().unwrap_or_default());
        let next = &page["pageInfo"]["endCursor"];
        if page["pageInfo"]["hasNextPage"] != true || !next.is_string() || *next == vars["after"] {
            break;
        }
        vars["after"] = next.clone();
    }
    Ok(out)
}

pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let q = format!(
        "query($after: String) {{ teams(first: 100, after: $after) {{ nodes {{ id key name }} {PAGE} }} }}"
    );
    Ok(all(a, &q, json!({}), "/teams", 20)
        .await?
        .iter()
        .map(|t| Choice {
            extra: opt(&t["key"]),
            ..Choice::new(
                t["id"].as_str().unwrap_or(""),
                t["name"].as_str().unwrap_or(""),
            )
        })
        .collect())
}

/// The team's workflow states an issue can be moved to. `duplicate` isn't
/// one: Linear sets it when an issue is marked a duplicate of another.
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
    v.retain(|s| s["type"] != "duplicate");
    v.sort_by(|x, y| {
        x["position"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&y["position"].as_f64().unwrap_or(0.0))
    });
    Ok(v.iter()
        .map(|s| Choice {
            done: finished(category(s["type"].as_str().unwrap_or(""))),
            ..Choice::new(
                s["id"].as_str().unwrap_or(""),
                s["name"].as_str().unwrap_or(""),
            )
        })
        .collect())
}

/// Issues as items, with the comments after the first page: all of them
/// for a first look or an import, else those newer than `since`.
async fn with_comments(a: &Api, nodes: &[Value], since: Option<i64>) -> Result<Vec<Item>> {
    let q = format!(
        "query($id: String!, $after: String) {{ issue(id: $id) {{ comments(first: 50, after: $after) {{
            nodes {{ {COMMENT} }} {PAGE} }} }} }}"
    );
    let mut out = vec![];
    for v in nodes {
        let mut it = map_item(v);
        let mut page = v["comments"].clone();
        let mut list = page["nodes"].as_array().cloned().unwrap_or_default();
        // Newest first, so stop at one from before the last sync.
        for _ in 0..100 {
            let oldest = list.last().and_then(|c| c["createdAt"].as_str());
            if page["pageInfo"]["hasNextPage"] != true
                || since.is_some_and(|s| oldest.is_some_and(|t| ms_of(t) <= s))
            {
                break;
            }
            let d = a
                .gql(
                    &q,
                    json!({"id": it.id, "after": page["pageInfo"]["endCursor"]}),
                )
                .await?;
            page = d["issue"]["comments"].clone();
            list.extend(page["nodes"].as_array().cloned().unwrap_or_default());
        }
        list.sort_by(|x, y| x["createdAt"].as_str().cmp(&y["createdAt"].as_str()));
        if it.comments.is_some() {
            it.comments = Some(map_comments(&list));
        }
        out.push(it);
    }
    Ok(out)
}

fn issues_query() -> String {
    format!(
        "query($f: IssueFilter, $after: String) {{ issues(first: 25, after: $after, filter: $f, orderBy: updatedAt) {{
            nodes {{ {} }} {PAGE} }} }}",
        issue_fields()
    )
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let mut f = json!({"team": {"id": {"eq": a.project}}});
    if let Some(t) = since {
        f["updatedAt"] = json!({"gt": super::iso_of(t)});
    }
    // The first sync reads the most recently updated; later ones everything since.
    let pages = if since.is_some() { ISSUE_PAGES } else { 8 };
    let nodes = all(a, &issues_query(), json!({"f": f}), "/issues", pages).await?;
    let mut out = with_comments(a, &nodes, since).await?;
    let named: HashSet<&str> = nodes
        .iter()
        .filter_map(|v| v["project"]["id"].as_str())
        .collect();
    out.extend(projects_of(a, named.into_iter().collect(), since).await?);
    Ok(out)
}

/// These issues, whenever they changed.
pub async fn items_by_id(a: &Api, ids: &[String]) -> Result<Vec<Item>> {
    let mut out = vec![];
    for some in ids.chunks(100) {
        let f = json!({"id": {"in": some}});
        let nodes = all(a, &issues_query(), json!({"f": f}), "/issues", 4).await?;
        out.extend(with_comments(a, &nodes, Some(super::now_ms())).await?);
    }
    Ok(out)
}

/// The projects with these ids, and the team's that changed since then
/// (all of the team's, without a time).
async fn projects_of(a: &Api, mut ids: Vec<&str>, since: Option<i64>) -> Result<Vec<Item>> {
    let q = format!(
        "query($f: ProjectFilter, $after: String) {{ projects(first: 50, after: $after, filter: $f, includeArchived: true, orderBy: updatedAt) {{
            nodes {{ id name description content url targetDate updatedAt archivedAt trashed
                status {{ name type }} lead {{ name displayName }} }} {PAGE} }} }}"
    );
    ids.sort_unstable();
    let mut team = json!({"accessibleTeams": {"some": {"id": {"eq": a.project}}}});
    if let Some(t) = since {
        team["updatedAt"] = json!({"gt": super::iso_of(t)});
    }
    let f = if ids.is_empty() {
        team
    } else {
        json!({"or": [{"id": {"in": ids}}, team]})
    };
    Ok(all(a, &q, json!({"f": f}), "/projects", 100)
        .await?
        .iter()
        .map(map_project)
        .collect())
}

/// The team's cycles that changed since then: renamed, moved or finished.
pub async fn cycles(a: &Api, since: i64) -> Result<Vec<PmSprint>> {
    let q = format!(
        "query($f: CycleFilter, $after: String) {{ cycles(first: 50, after: $after, filter: $f, includeArchived: true, orderBy: updatedAt) {{
            nodes {{ {CYCLE} }} {PAGE} }} }}"
    );
    let f = json!({"team": {"id": {"eq": a.project}}, "updatedAt": {"gt": super::iso_of(since)}});
    Ok(all(a, &q, json!({"f": f}), "/cycles", 20)
        .await?
        .iter()
        .filter_map(map_cycle)
        .collect())
}

async fn issue(a: &Api, id: &str) -> Result<Value> {
    let q = format!(
        "query($id: String!) {{ issue(id: $id) {{ {} }} }}",
        issue_fields()
    );
    Ok(a.gql(&q, json!({"id": id})).await?["issue"].clone())
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    Ok(map_item(&issue(a, id).await?))
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    let v = issue(a, id).await?;
    let mut items = with_comments(a, &[v], None).await?;
    Ok(items.remove(0).comments.unwrap_or_default())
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
    let q = format!(
        "query($t: String!, $after: String) {{ team(id: $t) {{ members(first: 100, after: $after) {{
            nodes {{ id name displayName email active }} {PAGE} }} }} }}"
    );
    Ok(all(a, &q, json!({"t": a.project}), "/team/members", 50)
        .await?
        .iter()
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

    #[test]
    fn cycles_projects_parents_and_points_map() {
        let v = json!({"id": "i2", "identifier": "ENG-2", "title": "Card form", "estimate": 5,
            "state": {"id": "st-r", "name": "In Review", "type": "started"},
            "cycle": {"id": "cy-5", "number": 5, "name": null, "description": "Checkout",
                "startsAt": "2026-12-07T00:00:00.000Z", "endsAt": "2026-12-21T00:00:00.000Z",
                "completedAt": null, "team": {"name": "Engineering"}},
            "project": {"id": "pr-1", "name": "Web"},
            "parent": {"id": "i1", "identifier": "ENG-1"}});
        let pm = map_item(&v).pm.unwrap();
        assert_eq!(
            (pm.status_name.as_str(), pm.category.as_str(), pm.epic),
            ("In Review", "doing", false)
        );
        let ids: Vec<&str> = pm.parents.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["i1", "project:pr-1"]);
        assert_eq!(pm.parents[1].field.as_ref().unwrap().value, "Web");
        let c = pm.sprint.unwrap();
        assert_eq!(
            (c.name.as_str(), c.goal.as_str(), c.state.as_str()),
            ("Cycle 5", "Checkout", "open")
        );
        assert_eq!(c.alias.as_deref(), Some("cycle:engineering:5"));
        assert_eq!(c.end.unwrap() - c.start.unwrap(), 14 * 86_400_000);
        assert!(pm.version.is_none());
        let m = map_item(
            &json!({"id": "i3", "projectMilestone": {"id": "m1", "name": "Beta",
            "description": null, "targetDate": "2027-02-01", "status": "next", "project": {"id": "pr-1"}}}),
        );
        let m = m.pm.unwrap().version.unwrap();
        assert_eq!(
            (m.name.as_str(), m.released, m.epic.as_deref()),
            ("Beta", false, Some("project:pr-1"))
        );
        assert!(m.target.is_some());
        assert_eq!(pm.fields[0].name, "Estimate (points)");
        assert_eq!(pm.fields[0].value, 5);
        // Zero is an estimate; none isn't.
        let zero = map_item(&json!({"id": "x", "estimate": 0})).pm.unwrap();
        assert_eq!(zero.fields[0].value, 0);
        let none = map_item(&json!({"id": "x", "estimate": null})).pm.unwrap();
        assert!(none.fields.is_empty() && none.sprint.is_none() && none.parents.is_empty());
    }

    #[test]
    fn states_have_categories() {
        for (ty, cat) in [
            ("triage", "todo"),
            ("backlog", "todo"),
            ("unstarted", "todo"),
            ("started", "doing"),
            ("completed", "done"),
            ("canceled", "cancelled"),
            ("duplicate", "cancelled"),
        ] {
            let it = map_item(&json!({"id": "x", "state": {"id": "s", "name": "S", "type": ty}}));
            assert_eq!(it.pm.unwrap().category, cat, "{ty}");
            assert_eq!(it.done, matches!(cat, "done" | "cancelled"), "{ty}");
        }
    }

    #[test]
    fn projects_map_to_epics() {
        let mut v = json!({"id": "pr-1", "name": "Web", "description": "The new site",
            "content": "# Plan", "url": "https://linear.app/acme/project/web",
            "targetDate": "2027-03-31", "status": {"name": "Planned", "type": "planned"},
            "lead": {"displayName": "Mia"}});
        let it = map_project(&v);
        assert!(it.group && !it.done);
        assert_eq!(it.id, "project:pr-1");
        assert_eq!(it.body, "The new site\n\n# Plan");
        assert_eq!(it.due.as_deref(), Some("2027-03-31"));
        let pm = it.pm.unwrap();
        assert!(pm.epic && pm.status_id.is_empty());
        assert_eq!(pm.category, "todo");
        v["status"] = json!({"name": "Shipped", "type": "completed"});
        v["archivedAt"] = json!("2027-04-01T00:00:00.000Z");
        assert_eq!(map_project(&v).pm.unwrap().category, "done");
        v["trashed"] = json!(true);
        let it = map_project(&v);
        assert_eq!(
            (it.status.as_str(), it.pm.unwrap().category.as_str()),
            ("Deleted", "cancelled")
        );
    }
}
