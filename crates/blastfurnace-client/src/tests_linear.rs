// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Linear's cycles, projects, sub-issues, estimates and workflow states as
//! sprints, epics, parents, fields and statuses, against a stand-in for
//! Linear's GraphQL API: following a team, and importing one.

use crate::tests::{card_field, comment_bodies, err, ok, tiny_server, Handler};
use crate::tests_projects::setup;
use crate::Client;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Shared = Arc<Mutex<Value>>;

fn cycle(n: i64, start: &str, end: &str) -> Value {
    json!({"id": format!("cy-{n}"), "number": n, "name": null, "description": null,
        "startsAt": format!("{start}T00:00:00.000Z"), "endsAt": format!("{end}T00:00:00.000Z"),
        "completedAt": null, "updatedAt": "2026-12-01T00:00:00.000Z", "team": {"name": "Engineering"}})
}

fn project(id: &str, name: &str, status: (&str, &str)) -> Value {
    json!({"id": id, "name": name, "description": "The new site", "content": null,
        "url": format!("https://linear.app/acme/project/{id}"), "targetDate": "2027-03-31",
        "status": {"name": status.0, "type": status.1}, "lead": {"name": "mia", "displayName": "Mia"},
        "updatedAt": "2026-12-01T00:00:00.000Z", "archivedAt": null, "trashed": null})
}

/// An issue as the stand-in keeps it: its cycle and project by id.
fn issue(n: i64, title: &str, state: &str, more: Value) -> Value {
    let mut v = json!({"id": format!("is-{n}"), "identifier": format!("ENG-{n}"), "title": title,
        "description": "", "url": format!("https://linear.app/acme/issue/ENG-{n}"),
        "priority": 0, "priorityLabel": "No priority", "dueDate": null, "estimate": null,
        "updatedAt": format!("2026-12-10T00:00:{:02}.000Z", 60 - n), "state": state, "assignee": null,
        "labels": {"nodes": []}, "cycle": null, "project": null, "parent": null, "comments": []});
    for (k, x) in more.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

const STATES: [(&str, &str, &str); 7] = [
    ("st-triage", "Triage", "triage"),
    ("st-back", "Backlog", "backlog"),
    ("st-todo", "Todo", "unstarted"),
    ("st-review", "In Review", "started"),
    ("st-done", "Done", "completed"),
    ("st-cancel", "Canceled", "canceled"),
    ("st-dup", "Duplicate", "duplicate"),
];

fn state_of(id: &str) -> Value {
    let s = STATES.iter().find(|s| s.0 == id).unwrap();
    json!({"id": s.0, "name": s.1, "type": s.2})
}

/// Whether a row passes the few filters we send.
fn passes(f: &Value, v: &Value) -> bool {
    if let Some(any) = f["or"].as_array() {
        return any.iter().any(|f| passes(f, v));
    }
    let id = f["id"]["in"]
        .as_array()
        .is_none_or(|l| l.contains(&v["id"]));
    let at = f["updatedAt"]["gt"]
        .as_str()
        .is_none_or(|t| v["updatedAt"].as_str().unwrap() > t);
    id && at
}

/// A page of a list, `size` at a time.
fn page(rows: Vec<Value>, after: &Value, size: usize) -> Value {
    let at: usize = after.as_str().map_or(0, |a| a.parse().unwrap());
    let end = (at + size).min(rows.len());
    json!({"nodes": rows[at..end], "pageInfo": {"hasNextPage": end < rows.len(),
        "endCursor": end.to_string()}})
}

fn mock() -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(json!({
        "cycles": [cycle(4, "2026-12-07", "2026-12-21"), cycle(5, "2026-12-21", "2027-01-04")],
        "projects": [project("pr-1", "Web", ("Planned", "planned")),
            project("pr-2", "Old site", ("Shipped", "completed")),
            project("pr-3", "Abandoned", ("Canceled", "canceled"))],
        "issues": [
            // Newest first, so the sub-issue is read before its parent.
            issue(1, "Card form", "st-review", json!({"parent": "is-2", "project": "pr-1",
                "cycle": "cy-4", "estimate": 5, "labels": {"nodes": [{"name": "web"}]}})),
            issue(2, "Checkout", "st-back", json!({"project": "pr-1"})),
            issue(3, "Redirects", "st-todo", json!({"project": "pr-2", "cycle": "cy-4"})),
            issue(4, "Dropped", "st-cancel", json!({"project": "pr-3"})),
            issue(5, "Fonts", "st-triage", json!({"project": "pr-1", "parent": "is-99",
                "comments": (1..=3).map(|n| json!({"id": format!("cm-{n}"), "body": format!("Note {n}"),
                    "createdAt": format!("2026-12-0{n}T00:00:00.000Z"),
                    "user": {"name": "mia", "displayName": "Mia"}})).collect::<Vec<_>>()}))],
        "sent": [], "limit": null})));
    let st = state.clone();
    let handler: Arc<Handler> = Arc::new(move |_method, _path, _h, body| {
        let req: Value = serde_json::from_slice(body).unwrap();
        let (q, v) = (req["query"].as_str().unwrap(), &req["variables"]);
        let mut s = st.lock().unwrap();
        // Limited for the next `times` calls.
        if s["limit"]["times"].as_i64().unwrap_or(0) > 0 {
            s["limit"]["times"] = json!(s["limit"]["times"].as_i64().unwrap() - 1);
            let wait = s["limit"]["wait"].as_i64().unwrap().to_string();
            return (
                s["limit"]["status"].as_u64().unwrap() as u16,
                vec![("Retry-After".into(), wait)],
                json!({"errors": [{"message": "Rate limit exceeded", "extensions": {"code": "RATELIMITED"}}]})
                    .to_string(),
            );
        }
        let by = |list: &str, id: &Value| -> Value {
            let rows = s[list].as_array().unwrap();
            rows.iter()
                .find(|r| r["id"] == *id)
                .cloned()
                .unwrap_or_default()
        };
        let comments = |i: &Value, after: &Value| {
            let mut rows = i["comments"].as_array().unwrap().clone();
            rows.reverse();
            page(rows, after, 2)
        };
        let full = |i: &Value| {
            let mut o = i.clone();
            o["state"] = state_of(i["state"].as_str().unwrap());
            o["cycle"] = by("cycles", &i["cycle"]);
            let p = by("projects", &i["project"]);
            o["project"] = if p["id"].is_string() {
                json!({"id": p["id"], "name": p["name"]})
            } else {
                Value::Null
            };
            if let Some(p) = i["parent"].as_str() {
                o["parent"] = json!({"id": p, "identifier": p.replace("is-", "ENG-")});
            }
            o["comments"] = comments(i, &Value::Null);
            o
        };
        let filtered = |list: &str| -> Vec<Value> {
            let mut rows = s[list].as_array().unwrap().clone();
            rows.retain(|r| passes(&v["f"], r));
            rows.sort_by(|a, b| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
            rows
        };
        let data = if q.contains("teams(") {
            json!({"teams": page(vec![json!({"id": "team-0", "key": "OPS", "name": "Operations"}),
                json!({"id": "team-1", "key": "ENG", "name": "Engineering"})], &v["after"], 1)})
        } else if q.contains("states(") {
            let rows: Vec<Value> = STATES.iter().map(|s| state_of(s.0)).collect();
            json!({"team": {"states": {"nodes": rows}}})
        } else if q.contains("members(") {
            json!({"team": {"members": {"nodes": []}}})
        } else if q.contains("issues(") {
            json!({"issues": page(filtered("issues").iter().map(full).collect(), &v["after"], 2)})
        } else if q.contains("projects(") {
            json!({"projects": page(filtered("projects"), &v["after"], 2)})
        } else if q.contains("cycles(") {
            json!({"cycles": page(filtered("cycles"), &v["after"], 2)})
        } else if q.contains("issueUpdate") {
            let id = &v["id"];
            let i = s["issues"]
                .as_array()
                .unwrap()
                .iter()
                .position(|x| x["id"] == *id)
                .unwrap();
            s["sent"].as_array_mut().unwrap().push(v["i"].clone());
            s["issues"][i]["state"] = v["i"]["stateId"].clone();
            s["issues"][i]["updatedAt"] = json!("2099-01-01T00:00:00.000Z");
            json!({"issueUpdate": {"success": true}})
        } else if q.contains("comments(first: 50") {
            json!({"issue": {"comments": comments(&by("issues", &v["id"]), &v["after"])}})
        } else if q.contains("issue(id") {
            json!({"issue": full(&by("issues", &v["id"]))})
        } else {
            panic!("unexpected query {q}");
        };
        (200, vec![], json!({"data": data}).to_string())
    });
    (format!("{}/graphql", tiny_server(handler)), state)
}

/// Changes a row in the stand-in; with `told`, Linear calls it updated.
fn change(state: &Shared, list: &str, id: &str, to: Value, told: bool) {
    let mut s = state.lock().unwrap();
    let rows = s[list].as_array_mut().unwrap();
    let r = rows.iter_mut().find(|r| r["id"] == id).unwrap();
    for (k, v) in to.as_object().unwrap() {
        r[k] = v.clone();
    }
    if told {
        r["updatedAt"] = json!("2099-01-01T00:00:00.000Z");
    }
}

fn tasks(c: &Client, space: &str) -> Vec<Value> {
    ok(c, json!({"action": "sync"}));
    ok(
        c,
        json!({"action": "tasks", "space": space, "include_closed": true}),
    )
    .as_array()
    .unwrap()
    .clone()
}

fn named(all: &[Value], title: &str) -> Value {
    all.iter()
        .find(|t| t["title"] == title)
        .unwrap_or_else(|| panic!("no {title} in {all:?}"))
        .clone()
}

/// A list's row by name (sprints, fields, statuses).
fn def(c: &Client, action: &str, space: &str, name: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    let all = ok(c, json!({"action": action, "space": space}));
    let mut found = all.as_array().unwrap().iter().filter(|d| d["name"] == name);
    let d = found
        .next()
        .unwrap_or_else(|| panic!("no {name} in {all}"))
        .clone();
    assert!(found.next().is_none(), "{name} twice in {all}");
    d
}

fn field(c: &Client, space: &str, task: &Value, name: &str) -> Value {
    let id = def(c, "field_defs", space, name)["id"].clone();
    task["fields"][id.as_str().unwrap()].clone()
}

fn post_state(c: &Client, post: &Value) -> Value {
    ok(c, json!({"action": "tree", "post": post}))["card"]["state"].clone()
}

#[test]
fn linear_sync_fills_sprints_epics_parents_and_points() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let (base, state) = mock();
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "linear", "token": "lin_api_x",
               "project": "ENG", "base": base}),
    );
    let sync = || {
        ok(
            &aiko,
            json!({"action": "tool_sync", "connection": added["id"]}),
        )
    };
    sync();
    let all = tasks(&ken, &space);
    // Four open issues and the two projects they're in: not the canceled
    // issue, nor the project only it was in.
    assert_eq!(all.len(), 6, "{all:?}");
    let (web, checkout, form) = (
        named(&all, "Web"),
        named(&all, "Checkout"),
        named(&all, "Card form"),
    );
    assert_eq!(web["kind"], "epic");
    assert_eq!(web["status"], "todo");
    assert!(web["due"].as_i64().unwrap() > 0);
    assert_eq!(web["rollup"]["total"], 3, "{web}");
    let tree = ok(&ken, json!({"action": "tree", "post": web["post"]}));
    assert_eq!(tree["body"], "The new site");
    let shown = &tree["card"];
    assert_eq!(shown["card"]["kind"], "linear_project", "{shown}");
    assert_eq!(card_field(shown, "Status"), "Planned");
    assert_eq!(card_field(shown, "Due"), "2027-03-31");
    // Its old project was finished, but an open issue is in it.
    let old = named(&all, "Old site");
    assert_eq!(
        (&old["kind"], &old["status"]),
        (&json!("epic"), &json!("done"))
    );
    assert_eq!(named(&all, "Redirects")["parent"], old["id"]);

    // A sub-issue goes under its parent issue; its project is a field.
    assert_eq!(checkout["parent"], web["id"]);
    assert_eq!(form["parent"], checkout["id"]);
    assert_eq!(field(&ken, &space, &form, "Project"), "Web");
    // One whose parent issue isn't here goes under the project, and the
    // parent is the field.
    let fonts = named(&all, "Fonts");
    assert_eq!(fonts["parent"], web["id"]);
    assert_eq!(field(&ken, &space, &fonts, "Parent issue"), "ENG-99");
    // Comments past Linear's first page, oldest first.
    let notes: Vec<String> = comment_bodies(&ken, fonts["post"].as_str().unwrap());
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes[0].contains("Note 1") && notes[2].contains("Note 3"));

    // The estimate is points, not a time.
    assert_eq!(field(&ken, &space, &form, "Estimate (points)"), 5);
    assert!(form["estimate_minutes"].is_null());
    assert_eq!(form["labels"], json!(["web"]));
    let c4 = def(&ken, "sprints", &space, "Cycle 4");
    assert_eq!(form["sprint"], c4["id"]);
    assert_eq!(
        (form["status"].as_str(), form["status_name"].as_str()),
        (Some("doing"), Some("In Review"))
    );
    assert_eq!(fonts["status_name"], "Triage");
    assert_eq!(fonts["status"], "todo");

    // A value people here keep in a field of their own stays.
    let mine = ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Risk", "type": "text"}),
    )["field"]
        .clone();
    ok(
        &aiko,
        json!({"action": "task_fields_set", "task": form["id"],
               "values": {mine.as_str().unwrap(): "High"}}),
    );
    // Read again, with nothing changed: nothing is written.
    for n in 1..=5 {
        change(&state, "issues", &format!("is-{n}"), json!({}), true);
    }
    for n in 1..=3 {
        change(&state, "projects", &format!("pr-{n}"), json!({}), true);
    }
    sync();
    let again = tasks(&ken, &space);
    // (The canceled issue changed since we followed the team, so it comes,
    // with its project.)
    assert_eq!(again.len(), 8, "{again:?}");
    assert_eq!(named(&again, "Dropped")["status"], "cancelled");
    assert_eq!(
        post_state(&ken, &named(&again, "Dropped")["post"]),
        "resolved"
    );
    assert_eq!(sync()["events"], 0);
    let form = named(&tasks(&ken, &space), "Card form");
    assert_eq!(field(&ken, &space, &form, "Risk"), "High");

    // Moved to the next cycle; the project renamed and started.
    change(
        &state,
        "issues",
        "is-1",
        json!({"cycle": "cy-5", "estimate": 8}),
        true,
    );
    change(
        &state,
        "projects",
        "pr-1",
        json!({"name": "Web shop", "status": {"name": "Building", "type": "started"}}),
        true,
    );
    sync();
    let all = tasks(&ken, &space);
    let form = named(&all, "Card form");
    let c5 = def(&ken, "sprints", &space, "Cycle 5");
    assert_eq!(form["sprint"], c5["id"]);
    assert_eq!(field(&ken, &space, &form, "Estimate (points)"), 8);
    let epic = named(&all, "Web shop");
    assert_eq!(
        (&epic["id"], &epic["status"]),
        (&web["id"], &json!("doing"))
    );

    // Cycle 4 closes and Linear moves what was open in it to cycle 5
    // without calling that issue updated.
    {
        let mut s = state.lock().unwrap();
        for i in s["issues"].as_array_mut().unwrap() {
            if i["id"] == "is-3" {
                i["cycle"] = json!("cy-5");
                i["updatedAt"] = json!("2026-12-10T00:00:00.000Z");
            }
        }
    }
    change(
        &state,
        "cycles",
        "cy-4",
        json!({"name": "Launch", "completedAt": "2026-12-20T00:00:00.000Z"}),
        true,
    );
    sync();
    let sp = def(&ken, "sprints", &space, "Launch");
    assert_eq!((&sp["id"], &sp["state"]), (&c4["id"], &json!("closed")));
    let redirects = named(&tasks(&ken, &space), "Redirects");
    assert_eq!(redirects["sprint"], c5["id"], "{redirects}");

    // Out of the project, out of the cycle, no estimate; then the project
    // is deleted and the other issue canceled.
    change(&state, "issues", "is-2", json!({"project": null}), true);
    change(
        &state,
        "issues",
        "is-1",
        json!({"project": null, "cycle": null, "estimate": null}),
        true,
    );
    change(&state, "projects", "pr-1", json!({"trashed": true}), true);
    change(
        &state,
        "issues",
        "is-3",
        json!({"state": "st-cancel"}),
        true,
    );
    sync();
    let all = tasks(&ken, &space);
    let (checkout, form) = (named(&all, "Checkout"), named(&all, "Card form"));
    assert!(checkout["parent"].is_null(), "{checkout}");
    assert_eq!(form["parent"], checkout["id"]);
    assert!(form["sprint"].is_null() && field(&ken, &space, &form, "Project").is_null());
    assert!(field(&ken, &space, &form, "Estimate (points)").is_null());
    let epic = named(&all, "Web shop");
    assert_eq!(epic["status"], "cancelled");
    assert_eq!(post_state(&ken, &epic["post"]), "resolved");
    let gone = named(&all, "Redirects");
    assert_eq!(
        (&gone["status"], &gone["status_name"]),
        (&json!("cancelled"), &json!("Canceled"))
    );
    assert_eq!(post_state(&ken, &gone["post"]), "resolved");

    // A short limit is waited for, whichever way Linear says it.
    for status in [429, 400] {
        state.lock().unwrap()["limit"] = json!({"times": 2, "wait": 0, "status": status});
        sync();
    }
    // A long one fails the sync, says so, and loses nothing.
    change(
        &state,
        "issues",
        "is-2",
        json!({"title": "Checkout v2"}),
        true,
    );
    state.lock().unwrap()["limit"] = json!({"times": 1, "wait": 900, "status": 429});
    err(
        &aiko,
        json!({"action": "tool_sync", "connection": added["id"]}),
    );
    let list = ok(&aiko, json!({"action": "tool_connections", "space": space}));
    assert!(
        list[0]["error"]
            .as_str()
            .unwrap()
            .contains("limiting requests"),
        "{list}"
    );
    sync();
    let list = ok(&aiko, json!({"action": "tool_connections", "space": space}));
    assert!(list[0]["error"].is_null(), "{list}");
    let checkout = named(&tasks(&ken, &space), "Checkout v2");

    // Closing it from here: the task follows, and the next sync is quiet.
    ok(
        &ken,
        json!({"action": "tool_action", "post": checkout["post"], "do": "close"}),
    );
    assert_eq!(
        state.lock().unwrap()["sent"],
        json!([{"stateId": "st-done"}])
    );
    assert_eq!(sync()["events"], 0);
    assert_eq!(named(&tasks(&ken, &space), "Checkout v2")["status"], "done");
    // Statuses to pick from leave out the one only Linear sets.
    let st = ok(
        &ken,
        json!({"action": "tool_statuses", "post": checkout["post"]}),
    );
    assert!(!st.to_string().contains("Duplicate"), "{st}");
    // A project's post isn't an issue to act on.
    let e = err(
        &ken,
        json!({"action": "tool_action", "post": epic["post"], "do": "close"}),
    );
    assert!(e.to_string().contains("is a project"), "{e}");
}

#[test]
fn linear_keeps_labels_where_furnace_is_not_an_agent() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "member"}),
    );
    let (base, _state) = mock();
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "linear", "token": "lin_api_x",
               "project": "ENG", "base": base}),
    );
    let sync = || {
        ok(
            &aiko,
            json!({"action": "tool_sync", "connection": added["id"]}),
        )
    };
    sync();
    let all = tasks(&ken, &space);
    let form = named(&all, "Card form");
    // The posts and tasks are there, under each other; the rest is labels.
    assert_eq!(form["parent"], named(&all, "Checkout")["id"]);
    assert_eq!(form["status"], "doing");
    assert!(form["sprint"].is_null() && form["status_id"].is_null());
    assert_eq!(
        form["labels"],
        json!(["web", "cycle:Cycle 4", "estimate (points):5", "project:Web"])
    );
    let feed = ok(&ken, json!({"action": "feed", "space": space}));
    assert_eq!(feed.as_array().unwrap().len(), 6);
    let list = ok(&aiko, json!({"action": "tool_connections", "space": space}));
    assert!(
        list[0]["error"].as_str().unwrap().contains("an agent"),
        "{list}"
    );
    assert!(list[0]["last_sync"].is_i64());

    // Made an agent, the next sync fills in what was held back.
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    sync();
    let form = named(&tasks(&ken, &space), "Card form");
    assert_eq!(form["labels"], json!(["web"]));
    assert_eq!(form["status_name"], "In Review");
    assert_eq!(
        form["sprint"],
        def(&ken, "sprints", &space, "Cycle 4")["id"]
    );
    let list = ok(&aiko, json!({"action": "tool_connections", "space": space}));
    assert!(list[0]["error"].is_null(), "{list}");
}

/// Waits for an import; answers the finished job.
fn import(c: &Client, req: Value) -> Value {
    let job = ok(c, req);
    for _ in 0..200 {
        let j = ok(c, json!({"action": "smelter_job", "id": job["job"]}));
        if j["state"] == "done" {
            assert_eq!(j["counts"]["errors"], 0, "{j}");
            return j;
        }
        assert!(j["state"] == "queued" || j["state"] == "running", "{j}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the import didn't finish");
}

fn connect(c: &Client, space: &str, base: &str) {
    let added = ok(
        c,
        json!({"action": "connect_tool", "space": space, "tool": "linear",
               "token": "lin_api_x", "project": "ENG", "base": base}),
    );
    ok(c, json!({"action": "tool_sync", "connection": added["id"]}));
}

#[test]
fn a_linear_import_places_tasks_and_a_connection_goes_on() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let (base, _state) = mock();
    let req = json!({"action": "smelter_import", "source": "linear", "space": space,
        "token": "lin_api_x", "project": "ENG", "base": base});
    let j = import(&aiko, req.clone());
    // The whole history: every issue and project.
    assert_eq!(j["counts"]["tasks"], 8, "{j}");
    assert_eq!(import(&aiko, req)["counts"]["tasks"], 0);
    let all = tasks(&ken, &space);
    let form = named(&all, "Card form");
    assert_eq!(form["parent"], named(&all, "Checkout")["id"]);
    assert_eq!(named(&all, "Web")["kind"], "epic");
    assert_eq!(named(&all, "Web")["rollup"]["total"], 3);
    assert_eq!(form["status_name"], "In Review");
    assert_eq!(field(&ken, &space, &form, "Estimate (points)"), 5);
    let dropped = named(&all, "Dropped");
    assert_eq!(dropped["status"], "cancelled");
    let c4 = def(&ken, "sprints", &space, "Cycle 4")["id"].clone();
    assert_eq!(form["sprint"], c4);

    connect(&aiko, &space, &base);
    let after = tasks(&ken, &space);
    assert_eq!(after.len(), 8, "{after:?}");
    assert_eq!(named(&after, "Card form")["id"], form["id"]);
    assert_eq!(def(&ken, "sprints", &space, "Cycle 4")["id"], c4);
    def(&ken, "status_defs", &space, "In Review");
    def(&ken, "field_defs", &space, "Estimate (points)");
}

#[test]
fn a_linear_file_places_tasks_and_a_connection_goes_on() {
    let (_url, _sd, dir, aiko, _ken, space) = setup();
    let (base, _state) = mock();
    let sp = space.as_str();
    let path = dir.path().join("linear.csv");
    std::fs::write(
        &path,
        "ID,Team,Title,Status,Estimate,Project ID,Project,Cycle Number,Cycle Start,Cycle End,Parent issue\n\
         ENG-1,Engineering,Card form,In Review,5,pr-1,Web,4,2026-12-07T00:00:00.000Z,2099-12-21T00:00:00.000Z,ENG-2\n\
         ENG-2,Engineering,Checkout,Backlog,,pr-1,Web,,,,\n",
    )
    .unwrap();
    import(
        &aiko,
        json!({"action": "smelter_import", "source": "linear", "space": space,
               "local_file": path.to_str().unwrap()}),
    );
    let all = tasks(&aiko, sp);
    assert_eq!(all.len(), 3, "{all:?}");
    let form = named(&all, "Card form");
    assert_eq!(form["parent"], named(&all, "Checkout")["id"]);
    let c4 = def(&aiko, "sprints", sp, "Cycle 4")["id"].clone();
    assert_eq!(form["sprint"], c4);
    // The file knows a cycle by its number only; the connection finds it.
    connect(&aiko, sp, &base);
    let all = tasks(&aiko, sp);
    assert_eq!(named(&all, "Card form")["id"], form["id"]);
    assert_eq!(named(&all, "Web")["rollup"]["total"], 3);
    assert_eq!(all.len(), 6, "{all:?}");
    assert_eq!(def(&aiko, "sprints", sp, "Cycle 4")["id"], c4);
}

#[test]
fn linear_milestones_are_versions_of_their_project() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let (base, state) = mock();
    let beta = |status: &str| {
        json!({"projectMilestone": {"id": "ms-1", "name": "Beta", "description": "Try it",
        "targetDate": "2027-02-01", "status": status, "project": {"id": "pr-1"}}})
    };
    change(&state, "issues", "is-2", beta("next"), false);
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "linear", "token": "lin_api_x",
               "project": "ENG", "base": base}),
    );
    let sync = || {
        ok(
            &aiko,
            json!({"action": "tool_sync", "connection": added["id"]}),
        );
        for who in [&aiko, &ken] {
            ok(who, json!({"action": "sync"}));
        }
    };
    let versions = || ok(&ken, json!({"action": "project_versions", "space": space}));
    sync();
    let all = tasks(&ken, &space);
    let v = versions();
    assert_eq!(v.as_array().unwrap().len(), 1, "{v}");
    let beta_id = v[0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        (&v[0]["name"], &v[0]["epic"], &v[0]["state"]),
        (&json!("Beta"), &named(&all, "Web")["id"], &json!("current")),
        "{v}"
    );
    assert_eq!(named(&all, "Checkout")["version"], json!(beta_id));

    // Released here, it stays so until Linear says something new.
    ok(
        &aiko,
        json!({"action": "version_release", "id": beta_id, "open_tasks": "keep"}),
    );
    change(&state, "issues", "is-2", json!({"title": "Pay"}), true);
    sync();
    assert_eq!(versions()[0]["state"], "released");
    change(&state, "issues", "is-2", beta("done"), true);
    sync();
    change(&state, "issues", "is-2", beta("next"), true);
    sync();
    assert_eq!(versions()[0]["state"], "current");

    // Put in a version of ours, it stays there; taken out of the
    // milestone in Linear, one that is in it leaves.
    let ours = ok(
        &aiko,
        json!({"action": "version_save", "space": space, "name": "2.0"}),
    )["version"]
        .clone();
    ok(&ken, json!({"action": "sync"}));
    let id = named(&tasks(&ken, &space), "Pay")["id"].clone();
    ok(
        &ken,
        json!({"action": "task_put_off", "task": id, "version": ours}),
    );
    change(&state, "issues", "is-2", json!({"title": "Paying"}), true);
    sync();
    assert_eq!(named(&tasks(&ken, &space), "Paying")["version"], ours);
    ok(
        &ken,
        json!({"action": "task_update", "task": id, "version": beta_id}),
    );
    change(
        &state,
        "issues",
        "is-2",
        json!({"projectMilestone": null, "title": "Paid"}),
        true,
    );
    sync();
    assert_eq!(named(&tasks(&ken, &space), "Paid")["version"], Value::Null);
}
