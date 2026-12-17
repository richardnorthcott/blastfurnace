// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: the Smelter importing a Slack export, a Trello board and a
//! Jira CSV, again (nothing doubles), refusing unsafe archives, and a live
//! Jira connection carrying on with the imported posts.

use crate::tests::{
    card_field, client, comment_bodies, err, ok, start_server, tiny_server, Handler,
};
use crate::Client;
use blastfurnace_server::smelter::zip;
use serde_json::{json, Value};

fn register(c: &Client, url: &str, handle: &str, name: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": name, "password": "correct horse battery"}),
    );
}

fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
    let p = dir.path().join(name);
    std::fs::write(&p, bytes).unwrap();
    p.to_string_lossy().to_string()
}

/// Waits for an import to finish; answers the job.
fn finish(c: &Client, job: &Value) -> Value {
    let id = job["job"].as_str().unwrap();
    for _ in 0..300 {
        let j = ok(c, json!({"action": "smelter_job", "id": id}));
        if !matches!(j["state"].as_str(), Some("queued" | "running")) {
            assert_eq!(j["state"], "done", "{j}");
            ok(c, json!({"action": "sync"}));
            return j;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the import didn't finish");
}

fn slack_export() -> Vec<u8> {
    let users = json!([
        {"id": "U1", "name": "aiko", "profile": {"real_name": "Aiko", "email": "aiko@acme.test"}},
        {"id": "U2", "name": "ken", "profile": {"real_name": "Ken Ito"}},
        {"id": "U3", "name": "mia", "profile": {"real_name": "Mia Chen"}}
    ]);
    let chans = json!([{"id": "C1", "name": "launch", "purpose": {"value": "The spring launch"}}]);
    let day1 = json!([
        {"type": "message", "subtype": "channel_join", "user": "U2", "ts": "1700000000.000100", "text": "<@U2> has joined the channel"},
        {"type": "message", "user": "U1", "ts": "1700000100.000200", "text": "*Launch* plan for <@U2>", "thread_ts": "1700000100.000200",
         "reply_count": 1, "reactions": [{"name": "+1", "users": ["U2", "U3"], "count": 2}],
         "files": [{"id": "F1", "name": "plan.pdf", "title": "Plan", "permalink": "https://acme.slack.com/files/U1/F1/plan.pdf",
                    "url_private": "https://files.slack.com/files-pri/T1-F1/plan.pdf?t=signed-link-placeholder"}]}
    ]);
    let day2 = json!([
        {"type": "message", "user": "U3", "ts": "1700090000.000300", "text": "Looks good", "thread_ts": "1700000100.000200"},
        {"type": "message", "user": "U3", "ts": "1700090100.000400", "text": "Venue is booked :tada:"}
    ]);
    zip::write(&[
        ("users.json", users.to_string().as_bytes()),
        ("channels.json", chans.to_string().as_bytes()),
        ("launch/2023-11-14.json", day1.to_string().as_bytes()),
        ("launch/2023-11-15.json", day2.to_string().as_bytes()),
    ])
}

#[test]
fn a_slack_export_becomes_posts_once_and_unsafe_zips_are_refused() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", "Aiko");
    register(&ken, &url, "ken", "Ken");

    let path = file(&dir, "slack.zip", &slack_export());
    // Ken admins no space: he may upload (his own Discord data package
    // is his to import) but not import a Slack workspace.
    let his = ok(
        &ken,
        json!({"action": "smelter_upload", "local_file": path}),
    );
    let e = err(
        &ken,
        json!({"action": "smelter_preview", "source": "slack", "file": his["upload"], "team_url": "https://acme.slack.com"}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    let up = ok(
        &aiko,
        json!({"action": "smelter_upload", "local_file": path}),
    );
    let upload = up["upload"].as_str().unwrap().to_string();
    let req = json!({"source": "slack", "file": upload, "team_url": "https://acme.slack.com"});

    let mut pv = req.clone();
    pv["action"] = json!("smelter_preview");
    let p = ok(&aiko, pv.clone());
    assert_eq!(p["counts"]["items"], 2, "{p}");
    assert_eq!(p["counts"]["comments"], 1);
    assert_eq!(p["counts"]["reactions"], 1);
    assert_eq!(p["counts"]["files"], 1);
    assert_eq!(p["counts"]["already_imported"], 0);
    // Aiko is a server admin, so #launch becomes a new space.
    assert_eq!(p["spaces"][0]["target"]["new"], true, "{p}");
    assert_eq!(p["ready"], true);
    let people = p["people"].as_array().unwrap();
    let by = |id: &str| people.iter().find(|x| x["id"] == id).unwrap().clone();
    assert_eq!(by("U1")["handle"], "aiko");
    assert_eq!(by("U1")["matched_by"], "name");
    assert_eq!(by("U2")["handle"], "ken");
    assert_eq!(by("U2")["matched_by"], "handle");
    assert!(by("U3")["account"].is_null());

    let mut im = req.clone();
    im["action"] = json!("smelter_import");
    let j = finish(&aiko, &ok(&aiko, im.clone()));
    assert_eq!(j["counts"]["posts"], 2, "{j}");
    assert_eq!(j["counts"]["comments"], 1);
    assert_eq!(j["counts"]["reactions"], 1);
    assert_eq!(j["counts"]["spaces_created"], 1);
    assert_eq!(j["request"].get("token"), None);

    let spaces = ok(&aiko, json!({"action": "spaces"}));
    let space = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "launch")
        .unwrap_or_else(|| panic!("{spaces}"))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    assert_eq!(feed.as_array().unwrap().len(), 2, "{feed}");
    let post = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Launch plan for Ken Ito")
        .unwrap_or_else(|| panic!("{feed}"))
        .clone();
    assert_eq!(post["card"]["kind"], "imported");
    assert_eq!(card_field(&post, "Source"), "Slack #launch");
    assert_eq!(card_field(&post, "Original author"), "Aiko (@aiko)");
    assert_eq!(card_field(&post, "Original date"), "2023-11-14 22:15 UTC");
    assert_eq!(
        card_field(&post, "Link"),
        "https://acme.slack.com/archives/C1/p1700000100000200"
    );
    assert!(post["card"].get("actions").is_none());
    assert_eq!(post["reactions"][0]["emoji"], "👍");
    let tree = ok(&aiko, json!({"action": "tree", "post": post["id"]}));
    let body = tree["body"].as_str().unwrap_or_else(|| panic!("{tree}"));
    assert!(
        body.starts_with("**Launch** plan for **Ken Ito**"),
        "{body}"
    );
    assert!(
        body.contains("[Plan](https://acme.slack.com/files/U1/F1/plan.pdf)"),
        "{body}"
    );
    assert!(!body.contains("?t="), "{body}");
    assert!(body.contains("2023-11-14 22:15 UTC"), "{body}");
    let comments = comment_bodies(&aiko, post["id"].as_str().unwrap());
    assert_eq!(comments.len(), 1);
    assert!(
        comments[0].starts_with("Looks good\n\n*— Mia Chen on Slack, 2023-11-15"),
        "{comments:?}"
    );
    // Ken was matched, so the new space has him.
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(
        ok(&ken, json!({"action": "feed", "space": space}))
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Again: nothing doubles.
    let p2 = ok(&aiko, pv);
    assert_eq!(p2["counts"]["already_imported"], 2);
    assert_eq!(p2["spaces"][0]["target"]["space"], space.as_str());
    let j2 = finish(&aiko, &ok(&aiko, im));
    assert_eq!(j2["counts"]["posts"], 0, "{j2}");
    assert_eq!(j2["counts"]["skipped"], 2);
    assert_eq!(j2["counts"]["comments_skipped"], 1);
    assert_eq!(j2["counts"]["spaces_created"], 0);
    assert_eq!(
        ok(&aiko, json!({"action": "feed", "space": space}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let jobs = ok(&aiko, json!({"action": "smelter_jobs"}));
    assert_eq!(jobs.as_array().unwrap().len(), 2);

    // An entry that climbs out of its folder: refused, nothing written.
    let evil = zip::write(&[
        ("channels.json", &b"[]"[..]),
        ("../../etc/cron.d/evil.json", &b"[]"[..]),
    ]);
    let e = err(
        &aiko,
        json!({"action": "smelter_preview", "source": "slack", "local_file": file(&dir, "evil.zip", &evil)}),
    );
    assert!(e["error"].as_str().unwrap().contains("unsafe"), "{e}");
    // An entry claiming more than an entry may be.
    let mut big = zip::write(&[("channels.json", &b"[]"[..]), ("users.json", &b"[]"[..])]);
    let cd = big.len() - 22 - (46 + "users.json".len());
    big[cd + 24..cd + 28].copy_from_slice(&(100u32 << 20).to_le_bytes());
    let e = err(
        &aiko,
        json!({"action": "smelter_preview", "source": "slack", "local_file": file(&dir, "big.zip", &big)}),
    );
    assert!(e["error"].as_str().unwrap().contains("too big"), "{e}");
    // A path on the server is for server admins.
    err(
        &ken,
        json!({"action": "smelter_preview", "source": "slack", "file": path}),
    );
}

const TRELLO: &str = r#"{
  "id": "5f0000000000000000000b01", "name": "Design",
  "members": [{"id": "m1", "fullName": "Ken", "username": "kenito"}],
  "lists": [{"id": "l1", "name": "Doing"}, {"id": "l2", "name": "Done"}],
  "labels": [{"id": "lb1", "name": "brand", "color": "green"}],
  "cards": [
    {"id": "65cb43a40000000000000c01", "idShort": 3, "name": "New logo", "desc": "Round", "idList": "l1",
     "idLabels": ["lb1"], "idMembers": ["m1"], "due": "2024-03-01T12:00:00.000Z", "closed": false,
     "shortUrl": "https://trello.com/c/abc", "attachments": []},
    {"id": "65cb43a40000000000000c02", "idShort": 4, "name": "Old site", "idList": "l2", "closed": false, "idMembers": []}
  ],
  "checklists": [],
  "actions": [{"id": "a1", "type": "commentCard", "date": "2024-02-14T09:00:00.000Z",
               "data": {"text": "Love it", "card": {"id": "65cb43a40000000000000c01"}},
               "memberCreator": {"id": "m1", "fullName": "Ken"}}]
}"#;

const JIRA: &str = "Summary,Issue key,Issue id,Issue Type,Status,Status Category,Priority,Assignee,Reporter,Created,Due date,Labels,Description,Comment\n\
Renew the certificate,OPS-7,10042,Task,To Do,To Do,High,Ken,Aiko,13/Feb/24 10:15 AM,01/Mar/24,infra,Before Friday,\"14/Feb/24 9:00 AM;acc-mia;Ordered it\"\n\
Old outage,OPS-2,10002,Bug,Done,Done,Low,,Aiko,01/Jan/24 9:00 AM,,,,\n";

/// Jira Cloud's API, for the one issue the CSV also has.
fn mock_jira() -> String {
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, _h, _body| {
        let (p, _q) = path.split_once('?').unwrap_or((path, ""));
        let issue = json!({"id": "10042", "key": "OPS-7", "fields": {
            "summary": "Renew the certificate",
            "description": {"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "Before Friday"}]}]},
            "status": {"id": "1", "name": "To Do", "statusCategory": {"key": "new"}},
            "assignee": null, "priority": {"name": "High"}, "duedate": "2024-03-01",
            "labels": ["infra"], "updated": "2026-12-17T01:00:00.000+0000"}});
        let out = match (method, p) {
            ("GET", "/rest/api/3/project/search") => {
                json!({"values": [{"id": "10000", "key": "OPS", "name": "Operations"}], "isLast": true})
            }
            ("GET", "/rest/api/3/project/10000/statuses") => json!([{"name": "Task", "statuses": [
                {"id": "1", "name": "To Do", "statusCategory": {"key": "new"}},
                {"id": "5", "name": "Done", "statusCategory": {"key": "done"}}]}]),
            ("POST", "/rest/api/3/search/jql") => json!({"issues": [issue], "isLast": true}),
            ("GET", "/rest/api/3/issue/10042") => issue,
            ("GET", "/rest/api/3/issue/10042/comment") => json!({"comments": [{"id": "9000",
                "author": {"displayName": "Mia"},
                "body": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Ordered it"}]}]}}]}),
            _ => return (404, vec![], "{}".into()),
        };
        (200, vec![], out.to_string())
    });
    tiny_server(handler)
}

#[test]
fn trello_and_jira_exports_become_tasks_and_a_live_connection_carries_on() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", "Aiko");
    register(&ken, &url, "ken", "Ken");
    let design = ok(
        &aiko,
        json!({"action": "create_space", "name": "Design", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let ops = ok(
        &aiko,
        json!({"action": "create_space", "name": "Ops", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for s in [&design, &ops] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": s, "handle": "ken"}),
        );
    }

    // Trello's board JSON, into Design.
    let tpath = file(&dir, "board.json", TRELLO.as_bytes());
    let p = ok(
        &aiko,
        json!({"action": "smelter_preview", "source": "trello", "space": design, "local_file": tpath}),
    );
    assert_eq!(p["counts"]["tasks"], 2, "{p}");
    assert_eq!(p["spaces"][0]["target"]["space"], design.as_str());
    let st = p["statuses"].as_array().unwrap();
    assert!(
        st.contains(&json!({"status": "Doing", "task": "doing", "items": 1})),
        "{p}"
    );
    assert!(
        st.contains(&json!({"status": "Done", "task": "done", "items": 1})),
        "{p}"
    );
    let j = finish(
        &aiko,
        &ok(
            &aiko,
            json!({"action": "smelter_import", "source": "trello", "space": design, "local_file": tpath}),
        ),
    );
    assert_eq!(j["counts"]["posts"], 2, "{j}");
    assert_eq!(j["counts"]["tasks"], 2);
    let tasks = ok(
        &aiko,
        json!({"action": "tasks", "space": design, "include_closed": true}),
    );
    let logo = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "New logo")
        .unwrap_or_else(|| panic!("{tasks}"))
        .clone();
    assert_eq!(logo["status"], "doing");
    assert_eq!(logo["owner"]["handle"], "ken");
    assert_eq!(logo["labels"], json!(["brand", "list:Doing"]));
    assert!(logo["due"].as_i64().unwrap() > 0);
    let feed = ok(&aiko, json!({"action": "feed", "space": design}));
    let old = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Old site")
        .unwrap()
        .clone();
    assert_eq!(old["state"], "resolved");
    assert_eq!(old["post_type"], "request");
    let logo_post = logo["post"].as_str().unwrap();
    let cs = comment_bodies(&aiko, logo_post);
    assert!(
        cs[0].starts_with("Love it\n\n*— Ken (@ken) on Trello, 2024-02-14 09:00 UTC*"),
        "{cs:?}"
    );

    // Jira's CSV, into Ops.
    let jpath = file(&dir, "jira.csv", JIRA.as_bytes());
    let jreq =
        json!({"action": "smelter_import", "source": "jira", "space": ops, "local_file": jpath});
    let j = finish(&aiko, &ok(&aiko, jreq.clone()));
    assert_eq!(j["counts"]["posts"], 2, "{j}");
    assert_eq!(j["counts"]["comments"], 1);
    let feed = ok(&aiko, json!({"action": "feed", "space": ops}));
    let cert = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Renew the certificate")
        .unwrap()
        .clone();
    assert_eq!(card_field(&cert, "Key"), "OPS-7");
    assert_eq!(card_field(&cert, "Status"), "To Do");
    assert_eq!(card_field(&cert, "Original author"), "Aiko (@aiko)");
    assert_eq!(card_field(&cert, "Original date"), "2024-02-13 10:15 UTC");
    let tasks = ok(
        &aiko,
        json!({"action": "tasks", "space": ops, "include_closed": true}),
    );
    let t = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "Renew the certificate")
        .unwrap();
    assert_eq!(t["priority"], 2);
    assert_eq!(t["owner"]["handle"], "ken");
    // Again: skipped.
    let j = finish(&aiko, &ok(&aiko, jreq));
    assert_eq!(
        (
            j["counts"]["posts"].as_i64(),
            j["counts"]["skipped"].as_i64()
        ),
        (Some(0), Some(2)),
        "{j}"
    );

    // Connecting Jira itself afterwards carries on with the imported post.
    let base = mock_jira();
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": ops, "tool": "jira", "token": "jt-1", "email": "aiko@acme.test", "project": "OPS", "base": base}),
    );
    ok(
        &aiko,
        json!({"action": "tool_sync", "connection": added["id"]}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": ops}));
    assert_eq!(feed.as_array().unwrap().len(), 2, "{feed}");
    let cert = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Renew the certificate")
        .unwrap()
        .clone();
    assert_eq!(cert["card"]["kind"], "jira_issue", "{cert}");
    // Its comment, read again from Jira, isn't repeated.
    assert_eq!(comment_bodies(&aiko, cert["id"].as_str().unwrap()).len(), 1);

    // Ken isn't a space admin: he may not import into Ops.
    let e = err(
        &ken,
        json!({"action": "smelter_preview", "source": "jira", "space": ops, "local_file": jpath}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
}
