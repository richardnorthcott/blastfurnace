// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The CSV exports of Jira, Asana, Linear, ClickUp and monday.com.
//!
//! Columns are found by header name (case and spacing aside), so an
//! export with columns left out or moved still reads. Which headers are
//! documented by each vendor and which are our best reading of real
//! exports is in docs/RUNNING.md.

use super::csv::{parse, Table};
use super::model::{day_of, time_of, Bundle, Comment, Item, Source, Task};
use crate::tongs::{linear, Pm, PmSprint};
use anyhow::{ensure, Result};
use std::collections::HashMap;

fn table(text: &str, need: &[&str], what: &str) -> Result<Table> {
    let t = Table::new(parse(text)?);
    ensure!(
        t.has(need),
        "invalid: that isn't a {what} CSV export (no {} column)",
        need[0]
    );
    Ok(t)
}

/// `[a,b]`, `a, b` or `a;b` as a list.
fn list(v: Option<&str>) -> Vec<String> {
    let v = v.unwrap_or("").trim();
    let v = v
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(v);
    v.split([',', ';'])
        .map(|s| s.trim().trim_matches('"').trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn add_label(labels: &mut Vec<String>, kind: &str, v: Option<&str>) {
    if let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) {
        let l = if kind.is_empty() {
            v.to_string()
        } else {
            format!("{kind}:{v}")
        };
        if !labels.contains(&l) {
            labels.push(l);
        }
    }
}

// MARK: Jira

/// Jira Cloud's "Export CSV (all fields)". Comments are repeated `Comment`
/// columns of `date;accountId;text`; attachments repeated `Attachment`
/// columns of `date;accountId;name;url`; labels and sprints repeat too.
pub fn jira(text: &str) -> Result<Bundle> {
    let t = table(text, &["Issue key", "Summary"], "Jira")?;
    let mut b = Bundle::new(Source::Jira);
    // Account ids to names, from the columns that carry both.
    let mut ids: HashMap<String, String> = HashMap::new();
    for r in &t.rows {
        for (n, i) in [
            ("Assignee", "Assignee Id"),
            ("Reporter", "Reporter Id"),
            ("Creator", "Creator Id"),
        ] {
            if let (Some(n), Some(i)) = (t.get(r, &[n]), t.get(r, &[i])) {
                ids.insert(i.to_string(), n.to_string());
            }
        }
    }
    for r in &t.rows {
        let Some(key) = t.get(r, &["Issue key"]) else {
            continue;
        };
        let id = t.get(r, &["Issue id"]).unwrap_or(key).to_string();
        let pk = t
            .get(r, &["Project key"])
            .or_else(|| key.split('-').next())
            .unwrap_or("JIRA")
            .to_string();
        let pname = t.get(r, &["Project name"]).unwrap_or(&pk).to_string();
        let container = b.container(&pk, &pname, "project");
        let mut labels = vec![];
        for l in t.all(r, "Labels") {
            for x in l.split_whitespace() {
                add_label(&mut labels, "", Some(x));
            }
        }
        add_label(&mut labels, "type", t.get(r, &["Issue Type"]));
        for s in t.all(r, "Sprint") {
            add_label(&mut labels, "sprint", Some(s));
        }
        add_label(
            &mut labels,
            "epic",
            t.get(r, &["Custom field (Epic Link)", "Parent summary", "Parent"]),
        );
        for c in t.all(r, "Component/s") {
            add_label(&mut labels, "component", Some(c));
        }
        let author = t
            .get(r, &["Reporter", "Creator"])
            .map(|n| b.person_named(n, None))
            .unwrap_or_default();
        let assignees = t
            .get(r, &["Assignee"])
            .map(|n| vec![b.person_named(n, None)])
            .unwrap_or_default();
        let mut comments = vec![];
        for (i, c) in t.all(r, "Comment").into_iter().enumerate() {
            let mut parts = c.splitn(3, ';');
            let (date, who, body) = (
                parts.next().unwrap_or(""),
                parts.next().unwrap_or(""),
                parts.next(),
            );
            let (created, who, body) = match body {
                Some(body) if time_of(date) != 0 => (time_of(date), who, body),
                _ => (0, "", c),
            };
            let who = ids.get(who).cloned().unwrap_or_else(|| who.to_string());
            comments.push(Comment {
                id: format!("{id}:comment:{i}"),
                author: if who.is_empty() {
                    "Someone".into()
                } else {
                    b.person_named(&who, None)
                },
                created,
                body: body.to_string(),
                ..Comment::default()
            });
        }
        let files = t
            .all(r, "Attachment")
            .into_iter()
            .filter_map(|a| {
                let parts: Vec<&str> = a.splitn(4, ';').collect();
                let url = parts.last()?.trim();
                url.starts_with("https://").then(|| {
                    let name = if parts.len() == 4 {
                        parts[2]
                    } else {
                        "attachment"
                    };
                    (name.to_string(), url.to_string())
                })
            })
            .collect();
        let status = t.get(r, &["Status"]).unwrap_or("").to_string();
        let cat = t
            .get(r, &["Status Category"])
            .unwrap_or("")
            .to_ascii_lowercase();
        let resolution = t.get(r, &["Resolution"]).unwrap_or("").to_ascii_lowercase();
        let site = t.get(r, &["Site"]).unwrap_or("");
        b.items.push(Item {
            id,
            key: Some(key.to_string()),
            container,
            title: t.get(r, &["Summary"]).unwrap_or(key).to_string(),
            body: t.get(r, &["Description"]).unwrap_or("").to_string(),
            author,
            created: time_of(t.get(r, &["Created"]).unwrap_or("")),
            url: if site.is_empty() {
                String::new()
            } else {
                format!("https://{site}/browse/{key}")
            },
            task: Some(Task {
                status,
                done: cat == "done" || t.get(r, &["Resolved"]).is_some(),
                cancelled: [
                    "won't do",
                    "won't fix",
                    "duplicate",
                    "declined",
                    "cancelled",
                ]
                .contains(&resolution.as_str()),
                assignees,
                due: t.get(r, &["Due date", "Due Date"]).and_then(day_of),
                priority: t.get(r, &["Priority"]).map(str::to_string),
            }),
            labels,
            comments,
            reactions: vec![],
            files,
            ..Item::default()
        });
    }
    Ok(b)
}

// MARK: Asana

/// Asana's project CSV export. It has no comments. Older exports mark a
/// section with a row whose name ends in `:`.
pub fn asana(text: &str) -> Result<Bundle> {
    let t = table(text, &["Task ID", "Name"], "Asana")?;
    let mut b = Bundle::new(Source::Asana);
    let mut section: Option<String> = None;
    for r in &t.rows {
        let Some(name) = t.get(r, &["Name"]) else {
            continue;
        };
        let Some(id) = t.get(r, &["Task ID"]) else {
            continue;
        };
        if name.ends_with(':') && t.get(r, &["Assignee", "Due Date", "Notes"]).is_none() {
            section = Some(name.trim_end_matches(':').to_string());
            continue;
        }
        let project = t
            .get(r, &["Projects"])
            .map(|p| p.split(',').next().unwrap_or(p).trim().to_string())
            .unwrap_or_else(|| "Asana".into());
        let container = b.container(&project.to_lowercase(), &project, "project");
        let mut labels = vec![];
        for tag in list(t.get(r, &["Tags"])) {
            add_label(&mut labels, "", Some(&tag));
        }
        let sec = t
            .get(r, &["Section/Column", "Section"])
            .map(str::to_string)
            .or(section.clone());
        add_label(&mut labels, "section", sec.as_deref());
        add_label(
            &mut labels,
            "parent",
            t.get(r, &["Parent Task", "Parent task"]),
        );
        let done = t.get(r, &["Completed At"]).is_some();
        let assignees = t
            .get(r, &["Assignee"])
            .map(|n| vec![b.person_named(n, t.get(r, &["Assignee Email"]))])
            .unwrap_or_default();
        b.items.push(Item {
            id: id.to_string(),
            container,
            title: name.to_string(),
            body: t.get(r, &["Notes"]).unwrap_or("").to_string(),
            created: time_of(t.get(r, &["Created At"]).unwrap_or("")),
            url: format!("https://app.asana.com/0/0/{id}"),
            task: Some(Task {
                status: sec.unwrap_or_else(|| {
                    if done {
                        "Completed".into()
                    } else {
                        "Open".into()
                    }
                }),
                done,
                cancelled: false,
                assignees,
                due: t.get(r, &["Due Date"]).and_then(day_of),
                priority: t.get(r, &["Priority"]).map(str::to_string),
            }),
            labels,
            ..Item::default()
        });
    }
    Ok(b)
}

// MARK: Linear

/// Linear's workspace CSV export. It has no comments; `ID` is the
/// identifier (`ENG-12`). Cycles have no id in it, so they're known by team
/// and number; of a project it has only the id and name.
pub fn linear(text: &str) -> Result<Bundle> {
    let t = table(text, &["ID", "Title"], "Linear")?;
    let mut b = Bundle::new(Source::Linear);
    let mut projects: Vec<Item> = vec![];
    for r in &t.rows {
        let Some(id) = t.get(r, &["ID", "Id"]) else {
            continue;
        };
        let team = t.get(r, &["Team"]).unwrap_or("Linear").to_string();
        let container = b.container(&team.to_lowercase(), &team, "team");
        let mut labels = vec![];
        for l in t.get(r, &["Labels"]).unwrap_or("").split(", ") {
            add_label(&mut labels, "", Some(l));
        }
        add_label(&mut labels, "project", t.get(r, &["Project"]));
        add_label(
            &mut labels,
            "cycle",
            t.get(r, &["Cycle Name"]).or(t.get(r, &["Cycle Number"])),
        );
        add_label(&mut labels, "parent", t.get(r, &["Parent issue"]));
        let mut pm = Pm::default();
        if let Some(key) = t.get(r, &["Parent issue"]) {
            pm.parents
                .push(linear::in_parent(&format!("key:{key}"), key));
        }
        if let (Some(pid), Some(name)) = (t.get(r, &["Project ID"]), t.get(r, &["Project"])) {
            let up = linear::in_project(pid, name);
            if !projects.iter().any(|p| p.id == up.id) {
                projects.push(Item {
                    id: up.id.clone(),
                    container: container.clone(),
                    title: name.to_string(),
                    task: Some(Task::default()),
                    pm: Some(Box::new(Pm {
                        epic: true,
                        ..Pm::default()
                    })),
                    ..Item::default()
                });
            }
            pm.parents.push(up);
        }
        if let Some(n) = t.get(r, &["Cycle Number"]) {
            let when = |k: &str| t.get(r, &[k]).map(time_of).filter(|t| *t > 0);
            let end = when("Cycle End");
            pm.sprint = Some(PmSprint {
                id: linear::cycle_alias(&team, n),
                name: t
                    .get(r, &["Cycle Name"])
                    .map_or_else(|| format!("Cycle {n}"), str::to_string),
                // The file doesn't say; a cycle past its end is over.
                state: if end.is_some_and(|e| e < blastfurnace_proto::now_ms()) {
                    "closed"
                } else {
                    "open"
                }
                .into(),
                start: when("Cycle Start"),
                end,
                ..PmSprint::default()
            });
        }
        if let Some(n) = t
            .get(r, &["Estimate"])
            .and_then(|e| serde_json::from_str::<serde_json::Number>(e).ok())
        {
            pm.fields.push(linear::estimate(n.into()));
        }
        let author = t
            .get(r, &["Creator"])
            .map(|n| b.person_named(n, None))
            .unwrap_or_default();
        let assignees = t
            .get(r, &["Assignee"])
            .map(|n| vec![b.person_named(n, None)])
            .unwrap_or_default();
        b.items.push(Item {
            id: id.to_string(),
            key: Some(id.to_string()),
            container,
            title: t.get(r, &["Title"]).unwrap_or(id).to_string(),
            body: t.get(r, &["Description"]).unwrap_or("").to_string(),
            author,
            created: time_of(t.get(r, &["Created"]).unwrap_or("")),
            task: Some(Task {
                status: t.get(r, &["Status"]).unwrap_or("").to_string(),
                done: t.get(r, &["Completed"]).is_some(),
                cancelled: t.get(r, &["Canceled", "Cancelled"]).is_some(),
                assignees,
                due: t.get(r, &["Due Date"]).and_then(day_of),
                priority: t.get(r, &["Priority"]).map(str::to_string),
            }),
            labels,
            pm: Some(Box::new(pm)),
            ..Item::default()
        });
    }
    b.items.extend(projects);
    Ok(b)
}

// MARK: ClickUp

/// ClickUp's task export. Dates are Unix times (with `… Text` columns
/// beside them); lists are `[a,b]`; attachments `[{"title","url"}]`.
/// Comments, when present, are read as JSON if they are, else as one comment.
pub fn clickup(text: &str) -> Result<Bundle> {
    let t = table(text, &["Task ID", "Task Name"], "ClickUp")?;
    let mut b = Bundle::new(Source::ClickUp);
    for r in &t.rows {
        let Some(id) = t.get(r, &["Task ID"]) else {
            continue;
        };
        let lname = t.get(r, &["List Name"]).unwrap_or("ClickUp").to_string();
        let container = b.container(&lname.to_lowercase(), &lname, "list");
        let mut labels = vec![];
        for tag in list(t.get(r, &["Tags"])) {
            add_label(&mut labels, "", Some(&tag));
        }
        add_label(&mut labels, "folder", t.get(r, &["Folder Name"]));
        add_label(&mut labels, "space", t.get(r, &["Space Name"]));
        let assignees = list(t.get(r, &["Assignees"]))
            .iter()
            .map(|n| b.person_named(n, None))
            .collect();
        let files = t
            .get(r, &["Attachments"])
            .and_then(|a| serde_json::from_str::<serde_json::Value>(a).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|a| {
                let url = a["url"].as_str()?;
                url.starts_with("https://").then(|| {
                    (
                        a["title"].as_str().unwrap_or("attachment").to_string(),
                        url.to_string(),
                    )
                })
            })
            .collect();
        let mut comments = vec![];
        if let Some(c) = t.get(r, &["Comments", "Task Comments"]) {
            match serde_json::from_str::<serde_json::Value>(c) {
                Ok(serde_json::Value::Array(cs)) => {
                    for (i, x) in cs.iter().enumerate() {
                        let body = x["text"]
                            .as_str()
                            .or(x["comment_text"].as_str())
                            .unwrap_or("")
                            .to_string();
                        if body.trim().is_empty() {
                            continue;
                        }
                        let by = x["by"]
                            .as_str()
                            .or(x["user"].as_str())
                            .or(x["user"]["username"].as_str())
                            .unwrap_or("Someone");
                        comments.push(Comment {
                            id: format!("{id}:comment:{i}"),
                            author: b.person_named(by, None),
                            created: time_of(&crate::tongs::sid(&x["date"])),
                            body,
                            ..Comment::default()
                        });
                    }
                }
                _ => comments.push(Comment {
                    id: format!("{id}:comment:0"),
                    author: "Someone".into(),
                    body: c.to_string(),
                    ..Comment::default()
                }),
            }
        }
        let status = t.get(r, &["Status"]).unwrap_or("").to_string();
        b.items.push(Item {
            id: id.to_string(),
            key: t.get(r, &["Task Custom ID"]).map(str::to_string),
            container,
            title: t.get(r, &["Task Name"]).unwrap_or(id).to_string(),
            body: t.get(r, &["Task Content"]).unwrap_or("").to_string(),
            created: time_of(
                t.get(r, &["Date Created", "Date Created Text"])
                    .unwrap_or(""),
            ),
            url: format!("https://app.clickup.com/t/{id}"),
            task: Some(Task {
                done: matches!(
                    status.to_ascii_lowercase().as_str(),
                    "closed" | "complete" | "done"
                ),
                status,
                cancelled: false,
                assignees,
                due: t.get(r, &["Due Date", "Due Date Text"]).and_then(day_of),
                priority: t.get(r, &["Priority"]).map(str::to_string),
            }),
            labels,
            comments,
            files,
            ..Item::default()
        });
    }
    Ok(b)
}

// MARK: monday.com

/// A monday.com board exported to Excel and saved as CSV: a row with the
/// board's name, then for each group a row with its name and a header row
/// starting `Name`, then its items. Column titles are the board's own, so
/// they're guessed from common names.
pub fn monday(text: &str) -> Result<Bundle> {
    let rows = parse(text)?;
    let mut b = Bundle::new(Source::Monday);
    let filled = |r: &[String]| r.iter().filter(|c| !c.trim().is_empty()).count();
    let board = rows
        .iter()
        .find(|r| filled(r) == 1)
        .map(|r| {
            r.iter()
                .find(|c| !c.trim().is_empty())
                .cloned()
                .unwrap_or_default()
        })
        .unwrap_or_else(|| "monday.com board".into());
    let container = b.container(&board.to_lowercase(), board.trim(), "board");
    let mut header: Option<Table> = None;
    let mut group: Option<String> = None;
    let mut seen = 0;
    for r in &rows {
        let first = r.first().map(|c| c.trim()).unwrap_or("");
        if first.eq_ignore_ascii_case("name") && filled(r) > 1 {
            header = Some(Table::new(vec![r.clone()]));
            continue;
        }
        if filled(r) == 1 && !first.is_empty() {
            if seen > 0 || header.is_some() {
                group = Some(first.to_string());
            }
            seen += 1;
            continue;
        }
        let Some(h) = &header else { continue };
        if first.is_empty() {
            continue;
        }
        let id = match h.get(r, &["Item ID", "Item Id", "ID"]) {
            Some(i) => i.to_string(),
            // No id column: one from where it is, stable across re-imports.
            None => {
                use sha2::Digest;
                let d = sha2::Sha256::digest(
                    format!("{board}\n{}\n{first}", group.as_deref().unwrap_or("")).as_bytes(),
                );
                format!("row:{}", hex::encode(&d[..10]))
            }
        };
        let mut labels = vec![];
        add_label(&mut labels, "group", group.as_deref());
        for tag in list(h.get(r, &["Tags", "Labels"])) {
            add_label(&mut labels, "", Some(&tag));
        }
        let assignees = list(h.get(r, &["Person", "Owner", "People", "Assignee", "Assignees"]))
            .iter()
            .map(|n| b.person_named(n, None))
            .collect();
        let status = h.get(r, &["Status"]).unwrap_or("").to_string();
        let due = h
            .get(r, &["Date", "Due date", "Due Date", "Deadline", "Timeline"])
            .and_then(|d| day_of(d.rsplit(" - ").next().unwrap_or(d)));
        let mut body = String::new();
        if let Some(s) = h.get(r, &["Subitems"]) {
            body = format!("Subitems: {s}");
        }
        b.items.push(Item {
            id,
            container: container.clone(),
            title: first.to_string(),
            body,
            created: time_of(h.get(r, &["Creation log", "Created"]).unwrap_or("")),
            task: Some(Task {
                done: crate::tongs::done_name(&status),
                status,
                cancelled: false,
                assignees,
                due,
                priority: h.get(r, &["Priority"]).map(str::to_string),
            }),
            labels,
            ..Item::default()
        });
    }
    ensure!(
        header.is_some(),
        "invalid: that isn't a monday.com board export (no row starting with Name)"
    );
    if !b.items.iter().any(|i| !i.id.starts_with("row:")) && !b.items.is_empty() {
        b.warnings.push("The export has no Item ID column, so items are known by board, group and name; renaming one in monday.com and importing again makes a second post.".into());
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const JIRA: &str = "Summary,Issue key,Issue id,Issue Type,Status,Status Category,Priority,Assignee,Assignee Id,Reporter,Reporter Id,Created,Due date,Labels,Labels,Sprint,Description,Comment,Comment,Attachment\n\
\"Renew the certificate\",OPS-7,10042,Task,In Progress,In Progress,High,Ken Ito,acc-ken,Aiko Tanaka,acc-aiko,13/Feb/24 10:15 AM,01/Mar/24,infra,urgent,Sprint 4,\"Before Friday\",\"14/Feb/24 9:00 AM;acc-ken;Ordered it; arrives Monday\",,\"13/Feb/24 10:20 AM;acc-aiko;quote.pdf;https://acme.atlassian.net/rest/api/3/attachment/content/1\"\n\
Old outage,OPS-2,10002,Bug,Done,Done,Low,,,Aiko Tanaka,acc-aiko,01/Jan/24 9:00 AM,,,,,,,,\n";

    #[test]
    fn jira_csv() {
        let b = jira(JIRA).unwrap();
        assert_eq!(b.containers[0].id, "OPS");
        assert_eq!(b.items.len(), 2);
        let it = &b.items[0];
        assert_eq!(
            (it.id.as_str(), it.key.as_deref()),
            ("10042", Some("OPS-7"))
        );
        assert_eq!(
            it.labels,
            vec!["infra", "urgent", "type:Task", "sprint:Sprint 4"]
        );
        let t = it.task.as_ref().unwrap();
        assert_eq!(t.status, "In Progress");
        assert!(!t.done);
        assert_eq!(t.due.as_deref(), Some("2024-03-01"));
        assert_eq!(b.name_of(&t.assignees[0]), "Ken Ito");
        assert_eq!(b.name_of(&it.author), "Aiko Tanaka");
        assert_eq!(it.comments.len(), 1);
        assert_eq!(it.comments[0].body, "Ordered it; arrives Monday");
        assert_eq!(b.name_of(&it.comments[0].author), "Ken Ito");
        assert_eq!(
            super::super::model::when(it.comments[0].created),
            "2024-02-14 09:00 UTC"
        );
        assert_eq!(it.files[0].0, "quote.pdf");
        assert!(b.items[1].task.as_ref().unwrap().done);
        assert!(jira("a,b\n1,2").is_err());
    }

    #[test]
    fn asana_csv() {
        let csv = "Task ID,Created At,Completed At,Last Modified,Name,Section/Column,Assignee,Assignee Email,Start Date,Due Date,Tags,Notes,Projects,Parent Task\n\
1201,2024-02-01,,2024-02-02,Write brief,In progress,Aiko Tanaka,aiko@acme.test,,2024-02-10,\"copy,web\",Two pages,Launch,\n\
1202,2024-02-01,2024-02-03,2024-02-03,Book venue,Done,,,,,,,Launch,1201\n";
        let b = asana(csv).unwrap();
        assert_eq!(b.items.len(), 2);
        let it = &b.items[0];
        assert_eq!(it.labels, vec!["copy", "web", "section:In progress"]);
        assert_eq!(
            b.person(&it.task.as_ref().unwrap().assignees[0])
                .unwrap()
                .email
                .as_deref(),
            Some("aiko@acme.test")
        );
        assert!(b.items[1].task.as_ref().unwrap().done);
        assert!(b.items[1].labels.contains(&"parent:1201".to_string()));
    }

    #[test]
    fn linear_csv() {
        let csv = "ID,Team,Title,Description,Status,Priority,Project,Creator,Assignee,Labels,Cycle Name,Created,Completed,Canceled,Due Date\n\
ENG-12,Engineering,Fix login,Breaks on Safari,In Progress,Urgent,Web,Aiko,Ken,\"bug, web\",Cycle 3,2024-02-13T10:15:00.000Z,,,2024-02-20\n\
ENG-9,Engineering,Drop IE,,Canceled,No priority,,Aiko,,,,2024-01-01T00:00:00.000Z,,2024-01-05T00:00:00.000Z,\n";
        let b = linear(csv).unwrap();
        let it = &b.items[0];
        assert_eq!(it.key.as_deref(), Some("ENG-12"));
        assert_eq!(
            it.labels,
            vec!["bug", "web", "project:Web", "cycle:Cycle 3"]
        );
        assert_eq!(
            it.task.as_ref().unwrap().priority.as_deref(),
            Some("Urgent")
        );
        assert!(b.items[1].task.as_ref().unwrap().cancelled);
    }

    #[test]
    fn linear_csv_places_issues() {
        let csv = "ID,Team,Title,Status,Estimate,Project ID,Project,Cycle Number,Cycle Name,Cycle Start,Cycle End,Parent issue\n\
ENG-2,Engineering,Card form,In Review,3,pr-1,Web,4,,2024-02-05T00:00:00.000Z,2024-02-19T00:00:00.000Z,ENG-1\n\
ENG-1,Engineering,Checkout,Todo,,pr-1,Web,,,,,\n";
        let b = super::linear(csv).unwrap();
        assert_eq!(b.items.len(), 3, "two issues and their project");
        let pm = b.items[0].pm.as_ref().unwrap();
        let ids: Vec<&str> = pm.parents.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["key:ENG-1", "project:pr-1"]);
        let c = pm.sprint.as_ref().unwrap();
        assert_eq!(
            (c.id.as_str(), c.name.as_str(), c.state.as_str()),
            ("cycle:engineering:4", "Cycle 4", "closed")
        );
        assert_eq!(pm.fields[0].value, 3);
        assert!(b.items[2].pm.as_ref().unwrap().epic);
        assert_eq!(b.items[2].title, "Web");
    }

    #[test]
    fn clickup_csv() {
        let csv = "Task ID,Task Name,Task Content,Status,Date Created,Due Date,Assignees,Tags,Priority,List Name,Attachments,Comments\n\
86abc,Ship it,Now,in progress,1707819300000,1708000000000,\"[Aiko Tanaka,Ken Ito]\",[launch],high,Sprint list,\"[{\"\"title\"\":\"\"a.png\"\",\"\"url\"\":\"\"https://t.clickup.com/a.png\"\"}]\",\"[{\"\"text\"\":\"\"On it\"\",\"\"by\"\":\"\"Ken Ito\"\",\"\"date\"\":1707819400000}]\"\n";
        let b = clickup(csv).unwrap();
        let it = &b.items[0];
        assert_eq!(it.task.as_ref().unwrap().assignees.len(), 2);
        assert_eq!(it.labels, vec!["launch"]);
        assert_eq!(it.files[0].1, "https://t.clickup.com/a.png");
        assert_eq!(it.comments[0].body, "On it");
        assert_eq!(it.created, 1_707_819_300_000);
    }

    #[test]
    fn monday_csv() {
        let csv = "Marketing board\n\nThis week\nName,Person,Status,Date,Item ID\nPrint flyers,Aiko Tanaka,Working on it,2024-02-20,5550001\nOrder banner,,Done,,5550002\n\nNext week\nName,Person,Status,Date,Item ID\nPlan event,Ken Ito,,2024-03-01,5550003\n";
        let b = monday(csv).unwrap();
        assert_eq!(b.containers[0].name, "Marketing board");
        assert_eq!(b.items.len(), 3);
        assert_eq!(b.items[0].labels, vec!["group:This week"]);
        assert_eq!(b.items[2].labels, vec!["group:Next week"]);
        assert!(b.items[1].task.as_ref().unwrap().done);
        assert_eq!(b.items[2].id, "5550003");
    }
}
