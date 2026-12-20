// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

fn form() -> Form {
    let fields = json!({"properties": {
        "文字列__1行_": {"type": "SINGLE_LINE_TEXT", "code": "文字列__1行_", "label": "件名"},
        "memo": {"type": "MULTI_LINE_TEXT", "code": "memo", "label": "詳細"},
        "note": {"type": "RICH_TEXT", "code": "note", "label": "経緯"},
        "who": {"type": "USER_SELECT", "code": "who", "label": "担当者"},
        "by": {"type": "DATE", "code": "by", "label": "対応期限"},
        "price": {"type": "NUMBER", "code": "price", "label": "金額（税込）"},
        "kind": {"type": "DROP_DOWN", "code": "kind", "label": "種別", "options": {
            "更新": {"label": "更新", "index": "1"}, "新規": {"label": "新規", "index": "0"}}},
        "tags": {"type": "CHECK_BOX", "code": "tags", "label": "区分", "options": {"Ａ": {"index": "0"}, "Ｂ": {"index": "1"}}},
        "met": {"type": "DATETIME", "code": "met", "label": "面談"},
        "site": {"type": "LINK", "code": "site", "label": "Web", "protocol": "WEB"},
        "papers": {"type": "FILE", "code": "papers", "label": "書類"},
        "rows": {"type": "SUBTABLE", "code": "rows", "label": "明細", "fields": {
            "item": {"type": "SINGLE_LINE_TEXT", "code": "item", "label": "品名"},
            "n": {"type": "NUMBER", "code": "n", "label": "数量"}}},
        "related": {"type": "REFERENCE_TABLE", "code": "related", "label": "関連案件"},
        "レコード番号": {"type": "RECORD_NUMBER", "code": "レコード番号", "label": "レコード番号"},
        "作成者": {"type": "CREATOR", "code": "作成者", "label": "作成者"},
        "作成日時": {"type": "CREATED_TIME", "code": "作成日時", "label": "作成日時"},
        "更新日時": {"type": "UPDATED_TIME", "code": "更新日時", "label": "更新日時"},
        "ステータス": {"type": "STATUS", "code": "ステータス", "label": "ステータス", "enabled": true},
        "作業者": {"type": "STATUS_ASSIGNEE", "code": "作業者", "label": "作業者"}}});
    let layout = json!({"layout": [
        {"type": "ROW", "fields": [{"type": "SINGLE_LINE_TEXT", "code": "文字列__1行_"}, {"type": "USER_SELECT", "code": "who"}]},
        {"type": "GROUP", "code": "g", "layout": [{"type": "ROW", "fields": [{"code": "price"}, {"code": "kind"}]}]},
        {"type": "SUBTABLE", "code": "rows", "fields": [{"code": "item"}]}]});
    let process = json!({"enable": true, "states": {
        "完了": {"name": "完了", "index": "2", "assignee": {"type": "ONE", "entities": []}},
        "未処理": {"name": "未処理", "index": "0", "assignee": {"type": "ONE", "entities": []}},
        "処理中": {"name": "処理中", "index": "1", "assignee": {"type": "ONE", "entities": [
            {"entity": {"type": "USER", "code": "tanaka"}}, {"entity": {"type": "USER", "code": "suzuki"}}]}}},
        "actions": [
            {"name": "処理開始", "from": "未処理", "to": "処理中"},
            {"name": "完了する", "from": "処理中", "to": "完了"},
            {"name": "差し戻す", "from": "処理中", "to": "未処理"}]});
    Form::parse(&json!({"name": "案件管理"}), &fields, &layout, &process)
}

fn reader() -> Reader {
    let f = form();
    let m = f.suggest();
    Reader::new(
        Place::parse("example.cybozu.com", "12").unwrap(),
        f,
        m,
        &HashMap::new(),
    )
}

fn rec() -> Value {
    json!({
        "$id": {"type": "__ID__", "value": "7"}, "$revision": {"type": "__REVISION__", "value": "3"},
        "レコード番号": {"value": "SALES-7"},
        "文字列__1行_": {"value": "見積もり①｜全角 @aiko"},
        "memo": {"value": "至急\nお願いします"},
        "note": {"value": "<div>電話<br>済み</div>"},
        "who": {"value": [{"code": "tanaka", "name": "田中 花子"}]},
        "by": {"value": "2026-12-25"},
        "price": {"value": "120000"},
        "kind": {"value": "新規"},
        "tags": {"value": ["Ａ", "Ｂ"]},
        "met": {"value": "2026-12-01T00:30:00Z"},
        "site": {"value": "https://customer.example/"},
        "papers": {"value": [{"fileKey": "k1", "name": "見積書.pdf", "size": "2048", "contentType": "application/pdf"}]},
        "rows": {"value": [
            {"id": "1", "value": {"item": {"value": "椅子|青"}, "n": {"value": "4"}}},
            {"id": "2", "value": {"item": {"value": "机\n大"}, "n": {"value": ""}}}]},
        "作成者": {"value": {"code": "suzuki", "name": "鈴木"}},
        "作成日時": {"value": "2026-12-01T00:00:00Z"}, "更新日時": {"value": "2026-12-02T00:00:00Z"},
        "ステータス": {"value": "処理中"},
        "作業者": {"value": [{"code": "tanaka", "name": "田中 花子"}]}})
}

#[test]
fn only_kintones_own_hosts() {
    for (site, host) in [
        ("example.cybozu.com", "example.cybozu.com"),
        ("https://Example.kintone.com/k/12/", "example.kintone.com"),
        ("example.s.cybozu.com", "example.cybozu.com"),
    ] {
        assert_eq!(host_of(site).unwrap(), host);
    }
    for bad in [
        "",
        "cybozu.com",
        "evil-cybozu.com",
        "a.evil-cybozu.com",
        "cybozu.com.example.com",
        "example.cybozu.com.evil.com",
        "example.cybozu.com@evil.com",
        "evil.com/example.cybozu.com",
        "evil.com?.cybozu.com",
        "evil.com#x.cybozu.com",
        "example.cybozu.com:8443",
        "http://example.cybozu.com",
        "a.b.cybozu.com",
        "-a.cybozu.com",
        "例.cybozu.com",
        "example.cybozu.com\n.evil.com",
        "example.kintone.dev",
    ] {
        assert!(host_of(bad).is_err(), "{bad}");
    }
}

#[test]
fn apps_and_guest_spaces() {
    let at = |project: &str| Place::parse("Example.cybozu.com", project);
    for (p, guest, app) in [
        ("12", None, 12),
        ("guest/5/12", Some(5), 12),
        ("https://example.cybozu.com/k/12/", None, 12),
        ("https://example.cybozu.com/k/12", None, 12),
        ("example.cybozu.com/k/12/show#record=3", None, 12),
        ("https://example.s.cybozu.com/k/12/?view=20", None, 12),
        ("https://example.cybozu.com/k/m/12/", None, 12),
        ("https://example.cybozu.com/k/guest/5/12/", Some(5), 12),
        (
            "https://example.cybozu.com/k/guest/5/12/?view=1",
            Some(5),
            12,
        ),
        ("https://example.cybozu.com/k/guest/5/m/12/", Some(5), 12),
    ] {
        let got = at(p).unwrap();
        assert_eq!((got.guest, got.app), (guest, app), "{p}");
        assert_eq!(got.host, "example.cybozu.com");
    }
    for bad in [
        "",
        "abc",
        "0",
        "-1",
        "12/13",
        "guest/5",
        "guest/x/12",
        "../12",
        "https://example.cybozu.com/",
        "https://example.cybozu.com/k/",
        "https://example.cybozu.com/k/guest/5/",
        "https://example.cybozu.com/k/admin/app/flow?app=12",
        "https://example.cybozu.com/o/12/",
        "http://example.cybozu.com/k/12/",
        "https://evil.com/k/12/",
        "https://evil.com/https://example.cybozu.com/k/12/",
        "https://example.cybozu.com@evil.com/k/12/",
        "https://example.cybozu.com:8443/k/12/",
    ] {
        assert!(at(bad).is_err(), "{bad}");
    }
    let e = at("https://other.cybozu.com/k/12/")
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("on other.cybozu.com, not on example.cybozu.com"),
        "{e}"
    );
    assert!(at("https://example.kintone.com/k/12/").is_err());
    let p = at("guest/5/12").unwrap();
    assert_eq!(
        p.url(7),
        "https://example.cybozu.com/k/guest/5/12/show#record=7"
    );
    assert_eq!(record_of(&p.item(7)).unwrap(), 7);
}

#[test]
fn guesses_a_mapping_and_takes_another() {
    let f = form();
    assert_eq!(f.fields[0].label, "件名", "in the form's order");
    assert_eq!(
        f.suggest(),
        FieldMap {
            title_field: Some("文字列__1行_".into()),
            body_field: Some("memo".into()),
            assignee_field: Some("who".into()),
            due_field: Some("by".into()),
        }
    );
    let names: Vec<&str> = f.states.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["未処理", "処理中", "完了"]);
    let cats = f.status_map(&HashMap::from([("未処理".into(), "doing".into())]));
    assert_eq!(
        (cats["未処理"].as_str(), cats["完了"].as_str()),
        ("doing", "done")
    );
    let m = FieldMap {
        title_field: Some("kind".into()),
        due_field: Some("".into()),
        ..FieldMap::default()
    };
    let m = f.check_map(Some(&m)).unwrap();
    assert_eq!(
        (m.title_field.as_deref(), m.due_field),
        (Some("kind"), None)
    );
    for bad in [
        json!({"title_field": "papers"}),
        json!({"title_field": "memo", "due_field": "price"}),
        json!({"title_field": "memo", "assignee_field": "作成者"}),
        json!({"title_field": "nothing"}),
    ] {
        let m: FieldMap = serde_json::from_value(bad.clone()).unwrap();
        assert!(f.check_map(Some(&m)).is_err(), "{bad}");
    }
    assert!(f
        .check_status_map(&HashMap::from([("保留".into(), "todo".into())]))
        .is_err());
    assert!(f.left_out()[0].contains("関連案件"));
}

#[test]
fn statuses_by_name() {
    for (n, want) in [
        ("未着手", "todo"),
        ("未完了", "todo"),
        ("対応中", "doing"),
        ("承認待ち", "doing"),
        ("確認済", "done"),
        ("完了", "done"),
        ("却下", "cancelled"),
        ("中止", "cancelled"),
        ("In progress", "doing"),
        ("Completed", "done"),
        ("Not started", "todo"),
    ] {
        assert_eq!(category(n, false, false), want, "{n}");
    }
    assert_eq!(category("申請", true, false), "todo");
    assert_eq!(category("保管", false, true), "done");
}

#[test]
fn a_record_keeps_everything() {
    let r = reader();
    let it = r.item(&rec(), true);
    assert_eq!(it.id, "example.cybozu.com:12:7");
    assert_eq!(it.key.as_deref(), Some("SALES-7"));
    assert_eq!(
        it.title, "見積もり①｜全角 @\u{2060}aiko",
        "nobody is mentioned"
    );
    assert_eq!(it.url, "https://example.cybozu.com/k/12/show#record=7");
    assert_eq!((it.status.as_str(), it.done), ("処理中", false));
    assert_eq!(it.assignees, ["田中 花子"]);
    assert_eq!(it.due.as_deref(), Some("2026-12-25"));
    assert_eq!(it.rev.as_deref(), Some("3"));
    for part in [
        "至急\nお願いします",
        "**経緯**\n\n電話\n済み",
        "| 金額（税込） | 120000 |",
        "| 区分 | Ａ, Ｂ |",
        // The process's own assignee, as another field is the assignee.
        "| 作業者 | 田中 花子 |",
        // 0:30 UTC, shown as Kintone shows it in Japan.
        "| 面談 | 2026-12-01 09:30 JST |",
        "**明細**\n\n| 品名 | 数量 |\n| --- | --- |\n| 椅子\\|青 | 4 |\n| 机 / 大 |  |",
        "- 見積書.pdf",
    ] {
        assert!(it.body.contains(part), "{part} in {}", it.body);
    }
    let pm = it.pm.as_ref().unwrap();
    assert_eq!(pm.status_id, "example.cybozu.com:12:処理中");
    assert_eq!(pm.category, "doing");
    let kept: Vec<(&str, FieldType, Value)> = pm
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.ty, f.value.clone()))
        .collect();
    assert!(kept.contains(&("金額（税込）", FieldType::Number, json!(120000))));
    assert!(kept.contains(&("種別", FieldType::Select, json!("新規"))));
    assert!(kept.contains(&("区分", FieldType::Multi, json!(["Ａ", "Ｂ"]))));
    assert!(kept.contains(&("Web", FieldType::Url, json!("https://customer.example/"))));
    let m = it.record.as_ref().unwrap();
    assert_eq!(m.author, ("suzuki".into(), "鈴木".into()));
    assert_eq!(m.files[0].size, 2048);
    let next: Vec<(&str, &str)> = m
        .next
        .iter()
        .map(|c| (c.name.as_str(), c.extra.as_deref().unwrap()))
        .collect();
    assert_eq!(next, [("完了", "完了する"), ("未処理", "差し戻す")]);
    let card = crate::tongs::card_for(crate::tongs::Tool::Kintone, &it, &[]);
    card.validate().unwrap();
    assert_eq!(card.kind, "kintone_record");
    let ids: Vec<&str> = card.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["comment", "status", "assign", "due", "close"]);
    assert_eq!(card.actions[1].params["statuses"][0]["name"], "完了");
}

#[test]
fn numbers_links_and_lengths_that_dont_fit_stay_in_the_body() {
    let r = reader();
    let mut v = rec();
    v["price"]["value"] = json!("12345678901234567890.5");
    v["site"]["value"] = json!("javascript:alert(1)");
    v["文字列__1行_"]["value"] = json!("長".repeat(300));
    v["memo"]["value"] = json!("文".repeat(40_000));
    let it = r.item(&v, true);
    let pm = it.pm.as_ref().unwrap();
    assert!(!pm
        .fields
        .iter()
        .any(|f| f.name == "金額（税込）" || f.name == "Web"));
    assert!(it.body.len() <= 60_000 && it.body.ends_with("the rest is in Kintone.*"));
    let m = it.record.as_ref().unwrap();
    assert!(!m.facts.iter().any(|f| f.1.contains("javascript")));
    // Nothing mapped and nothing there: still a title.
    let it = r.item(&json!({"$id": {"value": "8"}}), true);
    assert_eq!(it.title, "案件管理 #8");
    assert_eq!(it.updated, 0);
}

#[test]
fn errors_name_the_permission_and_never_the_content() {
    let body = |code: &str| {
        json!({"code": code, "id": "x", "message": "田中花子の住所 is wrong",
               "errors": {"record.by.value": {"messages": ["田中花子"]}}})
        .to_string()
    };
    let e = refused(403, &body("CB_NO02"), EDIT).to_string();
    assert!(
        e.contains("Edit records") && e.contains("Update app"),
        "{e}"
    );
    let e = refused(409, &body("GAIA_CO02"), EDIT);
    assert!(e.is::<Conflict>());
    assert!(refused(400, &body("GAIA_CO02"), EDIT).is::<Conflict>());
    assert!(refused(404, &body("GAIA_RE01"), VIEW)
        .to_string()
        .starts_with("not found"));
    assert!(refused(302, "", VIEW)
        .to_string()
        .contains("another address"));
    for s in [400, 401, 403, 404, 500, 520] {
        let e = refused(s, &body("CB_VA01"), VIEW).to_string();
        assert!(!e.contains("田中"), "{e}");
    }
    assert!(refused(400, &body("CB_VA01"), EDIT)
        .to_string()
        .contains("about by"));
}
