// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Kintone against a stand-in for its REST API: choosing a mapping,
//! following an app, acting on its records, and importing it over the API
//! and from a Shift_JIS CSV, then connecting without doubles.

use crate::tests::{card_field, comment_bodies, err, ok, tiny_server, Handler};
use crate::tests_projects::setup;
use crate::Client;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Shared = Arc<Mutex<Value>>;
const TOKEN: &str = "fake-kintone-token";

fn record(id: u64, title: &str, status: &str, at: &str) -> Value {
    json!({
        "$id": {"type": "__ID__", "value": id.to_string()},
        "$revision": {"type": "__REVISION__", "value": "1"},
        "レコード番号": {"type": "RECORD_NUMBER", "value": id.to_string()},
        "title": {"type": "SINGLE_LINE_TEXT", "value": title},
        "memo": {"type": "MULTI_LINE_TEXT", "value": "お客様より電話"},
        "who": {"type": "USER_SELECT", "value": [{"code": "ken", "name": "Ken"}]},
        "by": {"type": "DATE", "value": "2027-01-15"},
        "price": {"type": "NUMBER", "value": "120000"},
        "papers": {"type": "FILE", "value": []},
        "rows": {"type": "SUBTABLE", "value": [
            {"id": "1", "value": {"item": {"type": "SINGLE_LINE_TEXT", "value": "椅子"}, "n": {"type": "NUMBER", "value": "4"}}},
            {"id": "2", "value": {"item": {"type": "SINGLE_LINE_TEXT", "value": "机"}, "n": {"type": "NUMBER", "value": "2"}}}]},
        "作成者": {"type": "CREATOR", "value": {"code": "suzuki", "name": "鈴木 一郎"}},
        "作成日時": {"type": "CREATED_TIME", "value": "2026-12-01T00:30:00Z"},
        "更新日時": {"type": "UPDATED_TIME", "value": at},
        "ステータス": {"type": "STATUS", "value": status},
        "作業者": {"type": "STATUS_ASSIGNEE", "value": []}})
}

fn fields() -> Value {
    let f = |ty: &str, code: &str, label: &str| json!({"type": ty, "code": code, "label": label});
    let mut rows = f("SUBTABLE", "rows", "明細");
    rows["fields"] =
        json!({"item": f("SINGLE_LINE_TEXT", "item", "品名"), "n": f("NUMBER", "n", "数量")});
    json!({"title": f("SINGLE_LINE_TEXT", "title", "件名"), "memo": f("MULTI_LINE_TEXT", "memo", "詳細"),
        "who": f("USER_SELECT", "who", "担当者"), "by": f("DATE", "by", "期限"),
        "price": f("NUMBER", "price", "金額"), "papers": f("FILE", "papers", "書類"), "rows": rows,
        "レコード番号": f("RECORD_NUMBER", "レコード番号", "レコード番号"),
        "作成者": f("CREATOR", "作成者", "作成者"), "作成日時": f("CREATED_TIME", "作成日時", "作成日時"),
        "更新日時": f("UPDATED_TIME", "更新日時", "更新日時"), "ステータス": f("STATUS", "ステータス", "ステータス"),
        "作業者": f("STATUS_ASSIGNEE", "作業者", "作業者")})
}

fn process() -> Value {
    let s = |n: &str, i: u8| json!({"name": n, "index": i.to_string(), "assignee": {"type": "ONE", "entities": []}});
    json!({"enable": true, "revision": "1",
        "states": {"未処理": s("未処理", 0), "処理中": s("処理中", 1), "完了": s("完了", 2)},
        "actions": [{"name": "処理開始", "from": "未処理", "to": "処理中"},
                    {"name": "完了する", "from": "処理中", "to": "完了"},
                    {"name": "差し戻す", "from": "処理中", "to": "未処理"}]})
}

fn fail(status: u16, code: &str) -> (u16, Vec<(String, String)>, String) {
    // Kintone's message can quote a record; ours mustn't.
    (
        status,
        vec![],
        json!({"code": code, "id": "x1", "message": "お客様 秘密 is wrong"}).to_string(),
    )
}

/// A piece of a query between two marks.
fn between<'a>(q: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let rest = q.split_once(a)?.1;
    Some(rest.split_once(b).map_or(rest, |x| x.0))
}

fn query(st: &Value, b: &Value) -> Result<Value, &'static str> {
    let q = b["query"].as_str().unwrap_or("");
    let limit: usize = between(q, "limit ", " ")
        .and_then(|n| n.parse().ok())
        .unwrap_or(100);
    if limit > 500 || q.contains("offset") {
        return Err("GAIA_QU01");
    }
    let id = |r: &Value| r["$id"]["value"].as_str().unwrap().parse::<u64>().unwrap();
    let after: u64 = between(q, "$id > ", " ")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let among: Option<Vec<u64>> = between(q, "$id in (", ")").map(|l| {
        l.split(", ")
            .map(|n| n.trim_matches('"').parse().unwrap())
            .collect()
    });
    let since = between(q, "更新日時 >= \"", "\"").unwrap_or("");
    let mut rows: Vec<&Value> = st["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| id(r) > after && among.as_ref().is_none_or(|l| l.contains(&id(r))))
        .filter(|r| r["更新日時"]["value"].as_str().unwrap() >= since)
        .collect();
    if q.contains("$id asc") {
        rows.sort_by_key(|r| id(r));
    } else {
        rows.sort_by_key(|r| std::cmp::Reverse((r["更新日時"]["value"].as_str().unwrap(), id(r))));
    }
    rows.truncate(limit);
    Ok(json!({"records": rows, "totalCount": null}))
}

/// The API: app 12 of example.cybozu.com, one token.
fn stand_in(records: Vec<Value>) -> (Shared, String) {
    let state: Shared = Arc::new(Mutex::new(
        json!({"records": records, "comments": {}, "sent": [],
        "reads": 0, "limited": 0, "retry": "0", "no_process": false}),
    ));
    let st = state.clone();
    let handler: Arc<Handler> = Arc::new(move |method, path, h, body| {
        let mut st = st.lock().unwrap();
        if h.get("x-cybozu-api-token").map(String::as_str) != Some(TOKEN) {
            return fail(401, "GAIA_IA02");
        }
        st["reads"] = json!(st["reads"].as_u64().unwrap() + 1);
        if st["limited"].as_u64().unwrap() > 0 {
            st["limited"] = json!(st["limited"].as_u64().unwrap() - 1);
            let after = st["retry"].as_str().unwrap().to_string();
            return (429, vec![("Retry-After".into(), after)], "{}".into());
        }
        let read = h.get("x-http-method-override").map(String::as_str) == Some("GET");
        let m = if read { "GET" } else { method };
        let b: Value = serde_json::from_slice(body).unwrap_or_default();
        let good = |v: Value| (200, vec![], v.to_string());
        if m != "GET" {
            let sent = json!({"path": path, "body": b});
            st["sent"].as_array_mut().unwrap().push(sent);
        }
        let find = |st: &Value, id: &Value| {
            let id = id.as_u64().unwrap().to_string();
            st["records"]
                .as_array()
                .unwrap()
                .iter()
                .position(|r| r["$id"]["value"] == id.as_str())
        };
        match (
            m,
            path.strip_prefix("/k/v1/")
                .or(path.strip_prefix("/k/guest/5/v1/"))
                .unwrap_or(""),
        ) {
            ("GET", "app.json") => good(json!({"appId": "12", "name": "案件管理"})),
            ("GET", "app/form/fields.json") => good(json!({"properties": fields()})),
            ("GET", "app/form/layout.json") => good(
                json!({"layout": [{"type": "ROW", "fields": [{"code": "title"}, {"code": "memo"}]}]}),
            ),
            ("GET", "app/status.json") if st["no_process"] == true => fail(403, "CB_NO02"),
            ("GET", "app/status.json") => good(process()),
            ("GET", "records.json") => match query(&st, &b) {
                Ok(v) => good(v),
                Err(e) => fail(400, e),
            },
            ("GET", "record.json") => match find(&st, &b["id"]) {
                Some(i) => good(json!({"record": st["records"][i]})),
                None => fail(404, "GAIA_RE01"),
            },
            ("GET", "record/comments.json") => {
                let mut l = st["comments"][b["record"].to_string()]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                l.reverse();
                let (o, n) = (
                    b["offset"].as_u64().unwrap() as usize,
                    b["limit"].as_u64().unwrap() as usize,
                );
                if n > 10 {
                    return fail(400, "CB_VA01");
                }
                let page: Vec<Value> = l.iter().skip(o).take(n).cloned().collect();
                good(json!({"comments": page, "older": o + n < l.len(), "newer": o > 0}))
            }
            ("POST", "record/comment.json") => {
                let k = b["record"].to_string();
                let id = st["comments"][&k].as_array().map_or(0, Vec::len) + 1;
                let c = comment(id, "Administrator", b["comment"]["text"].as_str().unwrap());
                if st["comments"][&k].is_null() {
                    st["comments"][&k] = json!([]);
                }
                st["comments"][&k].as_array_mut().unwrap().push(c);
                good(json!({"id": id.to_string()}))
            }
            ("PUT", "record.json") | ("PUT", "record/status.json") => {
                let i = find(&st, &b["id"]).unwrap();
                let rev: u64 = st["records"][i]["$revision"]["value"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap();
                if b["revision"].as_str() != Some(rev.to_string().as_str()) {
                    return fail(409, "GAIA_CO02");
                }
                let mut up = 1;
                if path.ends_with("status.json") {
                    let p = process();
                    let now = st["records"][i]["ステータス"]["value"].clone();
                    let Some(x) = p["actions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|x| x["name"] == b["action"] && x["from"] == now)
                    else {
                        return fail(400, "GAIA_IL03");
                    };
                    st["records"][i]["ステータス"]["value"] = x["to"].clone();
                    up = 2;
                }
                for (k, v) in b["record"].as_object().into_iter().flatten() {
                    let v = match k.as_str() {
                        "who" => json!(v["value"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|u| json!({"code": u["code"], "name": "鈴木 一郎"}))
                            .collect::<Vec<_>>()),
                        _ => v["value"].clone(),
                    };
                    st["records"][i][k]["value"] = v;
                }
                st["records"][i]["$revision"]["value"] = json!((rev + up).to_string());
                st["records"][i]["更新日時"]["value"] = json!(now());
                good(json!({"revision": (rev + up).to_string()}))
            }
            ("GET", p) if p.starts_with("file.json?fileKey=") => (
                200,
                vec![("content-type".into(), "text/plain".into())],
                "見積の中身".into(),
            ),
            _ => fail(404, "CB_NF01"),
        }
    });
    let base = tiny_server(handler);
    (state, base)
}

fn comment(id: usize, who: &str, text: &str) -> Value {
    json!({"id": id.to_string(), "text": text, "createdAt": "2026-12-02T01:00:00Z",
        "creator": {"code": who, "name": who}, "mentions": []})
}

fn now() -> String {
    blastfurnace_proto::time::now_rfc3339_secs()
}

/// Changes a record in Kintone, as someone there would.
fn change(st: &Shared, i: usize, field: &str, v: Value) {
    let mut st = st.lock().unwrap();
    let r = &mut st["records"][i];
    r[field]["value"] = v;
    let rev: u64 = r["$revision"]["value"].as_str().unwrap().parse().unwrap();
    r["$revision"]["value"] = json!((rev + 1).to_string());
    r["更新日時"]["value"] = json!(now());
}

fn request(action: &str, space: &str, base: &str, more: Value) -> Value {
    let mut v = json!({"action": action, "space": space, "tool": "kintone", "source": "kintone",
        "site": "example.cybozu.com", "project": "12", "token": TOKEN, "base": base});
    for (k, x) in more.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

/// Connects and waits for the first sync.
fn connect(c: &Client, space: &str, base: &str, more: Value) -> String {
    let id = ok(c, request("connect_tool", space, base, more))["id"]
        .as_str()
        .unwrap()
        .to_string();
    for _ in 0..200 {
        let l = ok(c, json!({"action": "tool_connections", "space": space}));
        if !l[0]["last_sync"].is_null() {
            assert!(l[0]["error"].is_null(), "{l}");
            return id;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!(
        "the first sync didn't finish: {}",
        ok(c, json!({"action": "tool_connections"}))
    );
}

fn sync(c: &Client, id: &str) -> Value {
    let v = ok(c, json!({"action": "tool_sync", "connection": id}));
    ok(c, json!({"action": "sync"}));
    v
}

fn feed(c: &Client, space: &str) -> Vec<Value> {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "feed", "space": space, "limit": 100}))
        .as_array()
        .unwrap()
        .clone()
}

fn post(c: &Client, space: &str, title: &str) -> Value {
    let l = feed(c, space);
    let p = l
        .iter()
        .find(|p| p["title"] == title)
        .unwrap_or_else(|| panic!("no {title} in {l:?}"));
    let mut t = ok(c, json!({"action": "tree", "post": p["id"]}));
    for k in ["id", "title", "card", "state"] {
        t[k] = p[k].clone();
    }
    t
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

fn finish(c: &Client, job: &Value) -> Value {
    for _ in 0..300 {
        let j = ok(c, json!({"action": "smelter_job", "id": job["job"]}));
        if !matches!(j["state"].as_str(), Some("queued" | "running")) {
            assert_eq!(j["state"], "done", "{j}");
            return j;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the import didn't finish");
}

#[test]
fn an_app_is_mapped_followed_and_written_back() {
    let (_url, sd, _dir, aiko, ken, space) = setup();
    let (st, base) = stand_in(vec![
        record(3, "新しい見積もり", "未処理", "2026-12-10T00:00:00Z"),
        record(4, "終わった件", "完了", "2026-12-09T00:00:00Z"),
        record(5, "椅子の注文", "処理中", "2026-12-08T00:00:00Z"),
    ]);
    st.lock().unwrap()["comments"]["3"] = json!((1..=12)
        .map(|i| comment(i, "suzuki", &format!("コメント{i}")))
        .collect::<Vec<_>>());

    // Who may, and where a token may go.
    for a in [
        "tool_projects",
        "connect_tool",
        "smelter_preview",
        "smelter_import",
    ] {
        let e = err(&ken, request(a, &space, &base, json!({})));
        assert!(e.to_string().contains("forbidden"), "{a}: {e}");
    }
    for site in [
        "evil-cybozu.com",
        "cybozu.com.example.com",
        "a.b.cybozu.com",
    ] {
        let e = err(
            &aiko,
            request("tool_projects", &space, &base, json!({"site": site})),
        );
        assert!(
            e.to_string().contains("site is your Kintone address"),
            "{site}: {e}"
        );
    }
    for (project, says) in [
        (
            "https://other.cybozu.com/k/guest/5/12/",
            "on other.cybozu.com, not on example.cybozu.com",
        ),
        (
            "https://evil.example/k/12/",
            "isn't a Kintone app's address",
        ),
        (
            "https://example.cybozu.com/k/#/space/5",
            "isn't a Kintone app's address",
        ),
    ] {
        for a in ["tool_projects", "connect_tool", "smelter_preview"] {
            let e = err(
                &aiko,
                request(a, &space, &base, json!({"project": project})),
            )
            .to_string();
            assert!(e.contains(says), "{a} {project}: {e}");
        }
    }
    assert_eq!(st.lock().unwrap()["reads"], 0, "nothing was asked");
    let e = err(
        &aiko,
        request(
            "tool_projects",
            &space,
            &base,
            json!({"token": "fake-other-token"}),
        ),
    )
    .to_string();
    assert!(
        e.contains("refused the token") && !e.contains("fake-other-token") && !e.contains("秘密"),
        "{e}"
    );
    st.lock().unwrap()["no_process"] = json!(true);
    let e = err(&aiko, request("tool_projects", &space, &base, json!({}))).to_string();
    assert!(
        e.contains("View records"),
        "which permission is missing: {e}"
    );
    st.lock().unwrap()["no_process"] = json!(false);

    let l = ok(&aiko, request("tool_projects", &space, &base, json!({})));
    assert_eq!(
        (l[0]["id"].as_str(), l[0]["name"].as_str()),
        (Some("12"), Some("案件管理"))
    );
    assert_eq!(
        l[0]["fields"][0],
        json!({"code": "title", "label": "件名", "type": "SINGLE_LINE_TEXT"})
    );
    assert_eq!(l[0]["statuses"], json!(["未処理", "処理中", "完了"]));
    assert_eq!(
        l[0]["suggested"],
        json!({"title_field": "title", "body_field": "memo", "assignee_field": "who", "due_field": "by"})
    );
    assert_eq!(
        l[0]["status_map"],
        json!({"未処理": "todo", "処理中": "doing", "完了": "done"})
    );
    assert_eq!(l[0]["readers"], 2, "Aiko and Ken");

    let id = connect(
        &aiko,
        &space,
        &base,
        json!({"fields": {"title_field": "title", "body_field": "memo",
        "assignee_field": "who", "due_field": "by"}, "status_map": {"未処理": "todo"}, "name": "案件"}),
    );
    assert!(
        !feed(&aiko, &space)
            .iter()
            .any(|p| p["title"] == "終わった件"),
        "finished before we looked"
    );
    let p = post(&aiko, &space, "新しい見積もり");
    assert_eq!(p["card"]["kind"], "kintone_record");
    assert_eq!(card_field(&p, "Status"), "未処理");
    assert_eq!(card_field(&p, "Assignee"), "Ken");
    assert_eq!(card_field(&p, "金額"), "120000");
    assert_eq!(
        card_field(&p, "Link"),
        "https://example.cybozu.com/k/12/show#record=3"
    );
    let body = p["body"].as_str().unwrap();
    assert!(
        body.starts_with("お客様より電話") && body.contains("| 椅子 | 4 |\n| 机 | 2 |"),
        "{body}"
    );
    let pid = p["id"].as_str().unwrap().to_string();
    let cs = comment_bodies(&aiko, &pid);
    assert_eq!(
        cs.iter().filter(|c| c.contains("on Kintone")).count(),
        12,
        "two pages of ten: {cs:?}"
    );
    let t = tasks(&aiko, &space);
    let t = t.iter().find(|t| t["title"] == "新しい見積もり").unwrap();
    assert_eq!(t["status"], "todo");
    assert!(
        t["fields"]
            .as_object()
            .unwrap()
            .values()
            .any(|v| *v == 120_000),
        "{t}"
    );
    assert!(t["due"].is_i64());

    // Acting: a comment doesn't come back, and others' do though the record
    // didn't change.
    let act = |more: Value| {
        let mut v = json!({"action": "tool_action", "post": pid});
        for (k, x) in more.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    ok(&ken, act(json!({"do": "comment", "body": "了解です"})));
    st.lock().unwrap()["comments"]["3"]
        .as_array_mut()
        .unwrap()
        .push(comment(14, "suzuki", "お願いします"));
    sync(&aiko, &id);
    let cs = comment_bodies(&aiko, &pid);
    assert!(!cs.iter().any(|c| c.contains("了解です")), "{cs:?}");
    assert_eq!(
        cs.iter().filter(|c| c.contains("お願いします")).count(),
        1,
        "{cs:?}"
    );

    let s = ok(&ken, json!({"action": "tool_statuses", "post": pid}));
    assert_eq!(s.as_array().unwrap().len(), 1, "one way on from here: {s}");
    ok(&ken, act(json!({"do": "status", "status": "処理中"})));
    let sent = st.lock().unwrap()["sent"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["body"]
        .clone();
    assert_eq!(
        (sent["action"].as_str(), sent["revision"].as_str()),
        (Some("処理開始"), Some("1"))
    );
    ok(&ken, act(json!({"do": "due", "due": "2027-02-01"})));
    let who = ok(&ken, json!({"action": "tool_people", "post": pid}));
    assert!(
        who.as_array().unwrap().iter().any(|w| w["id"] == "suzuki"),
        "{who}"
    );
    ok(&ken, act(json!({"do": "assign", "assignee": "suzuki"})));
    let p = post(&aiko, &space, "新しい見積もり");
    assert_eq!(card_field(&p, "Status"), "処理中");
    assert_eq!(card_field(&p, "Due"), "2027-02-01");
    assert_eq!(card_field(&p, "Assignee"), "鈴木 一郎");
    let n = comment_bodies(&aiko, &pid).len();
    sync(&aiko, &id);
    assert_eq!(
        comment_bodies(&aiko, &pid).len(),
        n,
        "our own changes don't echo"
    );

    // Someone there was first: nothing is written, and the post shows theirs.
    change(&st, 0, "title", json!("見積もり（改）"));
    let writes = st.lock().unwrap()["sent"].as_array().unwrap().len();
    let e = err(&ken, act(json!({"do": "due", "due": "2027-03-01"}))).to_string();
    assert!(e.contains("conflict:"), "{e}");
    let e = st.lock().unwrap()["records"][0]["by"]["value"].clone();
    assert_eq!(e, "2027-02-01");
    assert!(st.lock().unwrap()["sent"].as_array().unwrap().len() > writes);
    let p = post(&aiko, &space, "見積もり（改）");
    assert_eq!(p["id"], pid.as_str(), "the same post, brought up to date");
    ok(&ken, act(json!({"do": "due", "due": ""})));
    assert_eq!(
        card_field(&post(&aiko, &space, "見積もり（改）"), "Due"),
        ""
    );
    let t = tasks(&aiko, &space);
    let t = t.iter().find(|t| t["title"] == "見積もり（改）").unwrap();
    assert!(t["due"].is_null(), "{t}");

    // Too many requests: waits a little, or rests.
    st.lock().unwrap()["limited"] = json!(2);
    change(&st, 2, "memo", json!("急ぎ"));
    sync(&aiko, &id);
    assert!(post(&aiko, &space, "椅子の注文")["body"]
        .as_str()
        .unwrap()
        .starts_with("急ぎ"));
    st.lock().unwrap()["limited"] = json!(1);
    st.lock().unwrap()["retry"] = json!("600");
    let e = err(&aiko, json!({"action": "tool_sync", "connection": id})).to_string();
    assert!(e.contains("limiting requests"), "{e}");

    // Another mapping rewrites what's here.
    let e = err(
        &ken,
        json!({"action": "tool_update", "connection": id, "name": "x"}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    let row = ok(
        &aiko,
        json!({"action": "tool_update", "connection": id,
        "fields": {"title_field": "memo", "assignee_field": "who"}, "status_map": {"処理中": "todo"}}),
    );
    assert_eq!(
        row["mapping"],
        json!({"title_field": "memo", "assignee_field": "who"})
    );
    sync(&aiko, &id);
    let p = post(&aiko, &space, "急ぎ");
    assert_eq!(
        card_field(&p, "件名"),
        "椅子の注文",
        "kept, though no longer the title"
    );
    assert!(
        !p["card"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "due"),
        "{p}"
    );
    let c = ok(&ken, json!({"action": "tool_connections", "space": space}));
    assert_eq!(c[0]["fields"]["title_field"], "memo");
    assert_eq!(c[0]["status_map"]["処理中"], "todo");
    assert!(!c.to_string().contains(TOKEN));

    // Deleted there: closed here, not removed.
    st.lock().unwrap()["records"]
        .as_array_mut()
        .unwrap()
        .remove(2);
    sync(&aiko, &id);
    let p = post(&aiko, &space, "急ぎ");
    assert_eq!(
        (p["state"].as_str(), card_field(&p, "Status").as_str()),
        (Some("resolved"), "Deleted in Kintone")
    );
    assert!(p["card"]["actions"].is_null(), "no buttons left: {p}");
    let t = tasks(&aiko, &space);
    assert_eq!(
        t.iter().find(|t| t["title"] == "急ぎ").unwrap()["status"],
        "cancelled"
    );

    // Near the day's limit: the sync says so and asks nothing.
    let day = blastfurnace_proto::now_ms().div_euclid(86_400_000);
    {
        let s = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
        s.conn()
            .execute(
                "UPDATE srv_tongs SET meta = json_set(meta, '$.calls', json(?1))",
                [json!({"day": day, "n": 3_000}).to_string()],
            )
            .unwrap();
    }
    let reads = st.lock().unwrap()["reads"].clone();
    let e = err(&aiko, json!({"action": "tool_sync", "connection": id})).to_string();
    assert!(e.contains("slow down") && e.contains("10,000"), "{e}");
    assert_eq!(st.lock().unwrap()["reads"], reads);
}

#[test]
fn an_app_is_imported_then_connected_without_doubles() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let mut one = record(1, "契約の更新", "処理中", "2026-12-10T00:00:00Z");
    one["papers"]["value"] = json!([
        {"fileKey": "k1", "name": "見積書.txt", "size": "15", "contentType": "text/plain"},
        {"fileKey": "k2", "name": "動画.mp4", "size": "999999999", "contentType": "video/mp4"}]);
    let (st, base) = stand_in(vec![
        one,
        record(2, "完了した件", "完了", "2026-12-09T00:00:00Z"),
    ]);
    st.lock().unwrap()["comments"]["1"] = json!([comment(1, "ken", "確認しました")]);
    let map = json!({"mapping": {"fields": {"title_field": "title", "body_field": "memo", "due_field": "by", "assignee_field": "who"},
        "statuses": {"処理中": "todo"}}});
    let v = ok(
        &aiko,
        request("smelter_preview", &space, &base, map.clone()),
    );
    assert_eq!(v["counts"]["items"], 2, "{v}");
    assert_eq!(v["counts"]["files"].as_u64(), Some(0));
    assert_eq!(v["fields"][0]["code"], "title");
    assert_eq!(v["suggested"]["title_field"], "title");
    assert_eq!(v["spaces"][0]["target"]["readers"], 2);
    let w = v["warnings"].to_string();
    assert!(
        w.contains("1 attachments are over") && w.contains("Comments are read when"),
        "{w}"
    );
    assert!(
        v["people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "login:ken" && p["handle"] == "ken"),
        "{v}"
    );
    assert!(feed(&aiko, &space).is_empty(), "a preview writes nothing");

    let j = finish(
        &aiko,
        &ok(&aiko, request("smelter_import", &space, &base, map.clone())),
    );
    assert_eq!(
        (
            j["counts"]["posts"].as_u64(),
            j["counts"]["comments"].as_u64(),
            j["counts"]["files"].as_u64(),
            j["counts"]["files_skipped"].as_u64()
        ),
        (Some(2), Some(1), Some(1), Some(1)),
        "{j}"
    );
    assert!(j["notes"].to_string().contains("upload limit"), "{j}");
    assert!(!j.to_string().contains(TOKEN));
    let p = post(&aiko, &space, "契約の更新");
    let pid = p["id"].clone();
    assert_eq!(
        card_field(&p, "Link"),
        "https://example.cybozu.com/k/12/show#record=1"
    );
    assert_eq!(card_field(&p, "Key"), "1");
    assert!(card_field(&p, "Original author").contains("鈴木 一郎"));
    let body = p["body"].as_str().unwrap();
    assert!(
        body.contains("| 品名 | 数量 |") && body.contains("- 動画.mp4"),
        "{body}"
    );
    assert!(p.to_string().contains("見積書.txt"));
    let t = tasks(&ken, &space);
    let t = t.iter().find(|t| t["title"] == "契約の更新").unwrap();
    assert_eq!(t["status"], "todo", "as mapped");
    assert!(t["owner"].to_string().contains("ken"), "{t}");

    let j = finish(
        &aiko,
        &ok(&aiko, request("smelter_import", &space, &base, map)),
    );
    assert_eq!(
        (
            j["counts"]["posts"].as_u64(),
            j["counts"]["comments"].as_u64(),
            j["counts"]["files"].as_u64()
        ),
        (Some(0), Some(0), Some(0)),
        "again: nothing new: {j}"
    );

    let id = connect(&aiko, &space, &base, json!({}));
    change(&st, 1, "title", json!("完了した件（追記）"));
    sync(&aiko, &id);
    let l = feed(&aiko, &space);
    assert_eq!(l.len(), 2, "{l:?}");
    assert_eq!(post(&aiko, &space, "契約の更新")["id"], pid);
    assert_eq!(
        comment_bodies(&aiko, pid.as_str().unwrap())
            .iter()
            .filter(|c| c.contains("確認しました"))
            .count(),
        1
    );
    assert_eq!(tasks(&aiko, &space).len(), 2);
    let f = ok(&aiko, json!({"action": "field_defs", "space": space}));
    assert_eq!(f.to_string().matches("\"金額\"").count(), 1, "{f}");
}

#[test]
fn a_shift_jis_csv_is_imported_then_connected_without_doubles() {
    let (_url, _sd, dir, aiko, _ken, space) = setup();
    let csv = "レコード番号,件名,詳細,担当者,期限,ステータス,金額,作成者,作成日時\r\n1,契約の更新,お客様より電話,ken,2027/01/15,処理中,120000,suzuki,2026/12/01 09:30\r\n";
    // In Shift_JIS.
    let (bytes, _, bad) = encoding_rs::SHIFT_JIS.encode(csv);
    assert!(!bad);
    let f = dir.path().join("export.csv");
    std::fs::write(&f, &bytes).unwrap();
    let mut req = json!({"action": "smelter_import", "source": "kintone", "space": space, "local_file": f.to_string_lossy()});
    let j = ok(&aiko, req.clone());
    for _ in 0..200 {
        let j = ok(&aiko, json!({"action": "smelter_job", "id": j["job"]}));
        if j["state"] == "failed" {
            assert!(j["error"].to_string().contains("which app"), "{j}");
            break;
        }
        assert_ne!(j["state"], "done", "it doesn't say which app it's from");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    req["site"] = json!("example.cybozu.com");
    req["project"] = json!("12");
    let j = finish(&aiko, &ok(&aiko, req));
    assert_eq!(j["counts"]["posts"], 1, "{j}");
    let p = post(&aiko, &space, "契約の更新");
    assert_eq!(card_field(&p, "Original date"), "2026-12-01 00:30 UTC");
    let (_st, base) = stand_in(vec![record(
        1,
        "契約の更新",
        "処理中",
        "2026-12-10T00:00:00Z",
    )]);
    connect(&aiko, &space, &base, json!({}));
    assert_eq!(feed(&aiko, &space).len(), 1);
    assert_eq!(
        post(&aiko, &space, "契約の更新")["card"]["kind"],
        "kintone_record"
    );
    let f = ok(&aiko, json!({"action": "field_defs", "space": space}));
    assert_eq!(
        f.to_string().matches("\"金額\"").count(),
        1,
        "the file's field goes on: {f}"
    );
}

#[test]
fn pages_past_ten_thousand_records() {
    let (_url, _sd, _dir, aiko, _ken, space) = setup();
    let all = (1..=10_050)
        .map(|i| {
            json!({"$id": {"value": i.to_string()}, "title": {"value": format!("件{i}")},
            "ステータス": {"value": "未処理"}, "更新日時": {"value": "2026-12-10T00:00:00Z"}})
        })
        .collect();
    let (st, base) = stand_in(all);
    let v = ok(&aiko, request("smelter_preview", &space, &base, json!({})));
    assert_eq!(v["counts"]["items"], 10_050);
    assert_eq!(v["counts"]["already_imported"], 0);
    let reads = st.lock().unwrap()["reads"].as_u64().unwrap();
    assert_eq!(reads, 4 + 21, "four for the form, then 500 at a time");
}

#[test]
fn an_app_in_a_guest_space_is_known_by_its_address() {
    let (_url, _sd, _dir, aiko, _ken, space) = setup();
    let (_st, base) = stand_in(vec![record(
        1,
        "共同案件",
        "処理中",
        "2026-12-10T00:00:00Z",
    )]);
    let at = json!({"project": "https://example.cybozu.com/k/guest/5/12/?view=20"});
    let l = ok(&aiko, request("tool_projects", &space, &base, at.clone()));
    assert_eq!(l[0]["id"], "guest/5/12");
    let v = ok(&aiko, request("smelter_preview", &space, &base, at.clone()));
    assert_eq!(v["counts"]["items"], 1, "{v}");
    connect(&aiko, &space, &base, at);
    let c = ok(&aiko, json!({"action": "tool_connections", "space": space}));
    assert_eq!(c[0]["project"]["id"], "guest/5/12");
    let p = post(&aiko, &space, "共同案件");
    assert_eq!(
        card_field(&p, "Link"),
        "https://example.cybozu.com/k/guest/5/12/show#record=1"
    );
}

/// Not a test: a Blastfurnace server and a Kintone stand-in to try an app
/// against, until it's stopped.
/// `cargo test -p blastfurnace-client --lib kintone_stand_in -- --ignored --nocapture`
#[test]
#[ignore]
fn kintone_stand_in() {
    let (url, _dir) = crate::tests::start_server();
    let mut one = record(1, "契約の更新", "処理中", &now());
    one["papers"]["value"] =
        json!([{"fileKey": "k1", "name": "見積書.txt", "size": "15", "contentType": "text/plain"}]);
    let (st, base) = stand_in(vec![
        one,
        record(2, "新しい見積もり", "未処理", &now()),
        record(3, "終わった件", "完了", &now()),
    ]);
    st.lock().unwrap()["comments"]["1"] = json!([comment(1, "suzuki", "確認しました")]);
    println!(
        "server {url}\nsite example.cybozu.com\nproject 12 (or https://example.cybozu.com/k/guest/5/12/)\ntoken {TOKEN}\nbase {base}"
    );
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
