// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Client approvals end to end: a real server, a stand-in relay that takes
//! the mail, and the client's page as a browser elsewhere would call it.

use crate::tests::{err, http, ok};
use crate::tests_onboarding::{relay, server, Srv};
use serde_json::{json, Value};

fn token(text: &str) -> String {
    let at = text.find("/approve#t=").expect("a link") + "/approve#t=".len();
    text[at..].split_whitespace().next().unwrap().to_string()
}

fn see(sv: &Srv, t: &str) -> (u16, Value) {
    let r = http()
        .get(format!("{}/v1/public/approval", sv.url))
        .header("x-approval-token", t)
        .send()
        .unwrap();
    (r.status().as_u16(), r.json().unwrap())
}

fn say(sv: &Srv, t: &str, body: Value) -> (u16, Value) {
    let r = http()
        .post(format!("{}/v1/public/approval", sv.url))
        .header("x-approval-token", t)
        .json(&body)
        .send()
        .unwrap();
    (r.status().as_u16(), r.json().unwrap())
}

#[test]
fn a_client_approves_without_an_account() {
    let sv = server();
    let aiko = sv.admin();
    let ken = sv.invite(&aiko, "ken");
    let gus = sv.invite(&aiko, "gus");
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Studio", "kind": "closed"}),
    )["space"]
        .clone();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "gus", "role": "guest"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let post = ok(&aiko, json!({"action": "post", "space": space, "title": "New logo", "body": "Is **this** the one?"}))["post"].clone();
    let file = sv_file(&aiko, &post);
    let ask = json!({"action": "client_approval_ask", "post": post, "email": "Dee@Client.example", "name": "Dee @ken",
                     "cc": ["ken"], "due_at": blastfurnace_proto::now_ms() + 12 * 3_600_000, "message": "Thanks!"});

    // @furnace has to be there to say what the client answered.
    let e = err(&aiko, ask.clone());
    assert!(e.to_string().contains("@furnace"), "{e}");
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );

    // Without mail there is a link to send another way, and that is noted.
    let a = ok(&aiko, ask.clone());
    assert_eq!(
        (&a["mail"], &a["state"], &a["client"]["email"]),
        (
            &json!("no_mail"),
            &json!("pending"),
            &json!("dee@client.example")
        )
    );
    assert!(err(&aiko, ask.clone()).to_string().contains("already"));
    // What she did herself doesn't need her.
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(ok(&aiko, json!({"action": "needs_you_count"})), json!(0));
    let card = ok(&aiko, json!({"action": "tree", "post": post}))["card"].clone();
    assert_eq!(
        (&card["unread"], &card["unread_comments"], &card["bump"]),
        (&json!(false), &json!(0), &Value::Null),
        "{card}"
    );
    let id = a["id"].clone();
    let l = ok(
        &aiko,
        json!({"action": "client_approval_do", "id": id, "do": "link"}),
    );
    assert_eq!(l["link_copied"], true);
    let old = token(l["link"].as_str().unwrap());
    assert_eq!(see(&sv, &old).0, 200);
    ok(
        &aiko,
        json!({"action": "client_approval_do", "id": id, "do": "new_link"}),
    );
    assert_eq!(see(&sv, &old).0, 404, "the old link has ended");
    ok(
        &aiko,
        json!({"action": "client_approval_do", "id": id, "do": "cancel"}),
    );

    // By mail.
    let r = relay();
    r.connect(&aiko);
    let a = ok(&aiko, ask);
    let id = a["id"].clone();
    assert_eq!(a["mail"], "sent", "{a}");
    let m = r.mail("dee@client.example", 1);
    let text = m["text"].as_str().unwrap();
    assert!(
        text.contains("Aiko asks for your approval of “New logo”") && text.contains("Thanks!"),
        "{text}"
    );
    let t = token(text);
    let (code, v) = see(&sv, &t);
    assert_eq!(
        (code, &v["title"], &v["body"], &v["round"]),
        (
            200,
            &json!("New logo"),
            &json!("Is **this** the one?"),
            &json!(1)
        )
    );
    assert!(
        !v.to_string().contains("dee@client.example"),
        "the page doesn't repeat the address"
    );
    assert_eq!(v["files"][0]["name"], "logo.txt", "{v}");
    // Its file, and no other; nothing without the token.
    let get = |id: &str, t: &str| {
        http()
            .get(format!("{}/v1/public/approval/file/{id}", sv.url))
            .header("x-approval-token", t)
            .send()
            .unwrap()
    };
    let f = get(&file, &t);
    assert_eq!(
        (
            f.status().as_u16(),
            f.headers()["content-type"].to_str().unwrap()
        ),
        (200, "application/octet-stream")
    );
    assert_eq!(f.text().unwrap(), "a logo");
    assert_eq!(get("f_other", &t).status().as_u16(), 404);
    let mut bad = t.clone();
    bad.replace_range(t.len() - 1.., if t.ends_with('0') { "1" } else { "0" });
    assert_eq!(get(&file, &bad).status().as_u16(), 404);
    for x in [bad.as_str(), "", "x.y"] {
        assert_eq!(see(&sv, x).0, 404);
        assert_eq!(say(&sv, x, json!({"answer": "approve", "round": 1})).0, 404);
    }

    // Not yet, with words that mention nobody; the team is told.
    let (code, v) = say(
        &sv,
        &t,
        json!({"answer": "not_yet", "text": "Bluer please @aiko", "round": 1}),
    );
    assert_eq!((code, &v["state"]), (200, &json!("declined")), "{v}");
    ok(&ken, json!({"action": "sync"}));
    let b = ok(&ken, json!({"action": "tree", "post": post})).to_string();
    assert!(
        b.contains("Bluer please ＠aiko")
            && b.contains("client_approval")
            && b.contains("@aiko @ken"),
        "{b}"
    );
    // The team writes back, and it is mailed.
    ok(
        &ken,
        json!({"action": "client_approval_do", "id": id, "do": "reply", "text": "Here it comes"}),
    );
    assert!(r.mail("dee@client.example", 2)["text"]
        .as_str()
        .unwrap()
        .contains("Here it comes"));
    // Someone else's to change, and not a guest's to see.
    assert_eq!(
        err(
            &ken,
            json!({"action": "client_approval_do", "id": id, "do": "cancel"})
        )["code"],
        "forbidden"
    );
    ok(&gus, json!({"action": "sync"}));
    assert_eq!(
        ok(&gus, json!({"action": "client_approvals"}))["approvals"],
        json!([])
    );
    assert!(err(
        &gus,
        json!({"action": "client_approval_do", "id": id, "do": "reply", "text": "x"})
    )
    .to_string()
    .contains("forbidden"));

    // The post changes: the client still sees what they were shown, until asked again.
    ok(
        &aiko,
        json!({"action": "edit_post", "post": post, "body": "Bluer"}),
    );
    let l = ok(&ken, json!({"action": "client_approvals", "post": post}))["approvals"][0].clone();
    assert_eq!(
        (&l["changed"], &l["state"], &l["cc"][0]["handle"]),
        (&json!(true), &json!("declined"), &json!("ken"))
    );
    assert_eq!(see(&sv, &t).1["body"], "Is **this** the one?");
    ok(
        &aiko,
        json!({"action": "client_approval_do", "id": id, "do": "again"}),
    );
    let (code, v) = say(&sv, &t, json!({"answer": "approve", "round": 1}));
    assert!(
        code == 400 && v["error"].as_str().unwrap().starts_with("conflict"),
        "{v}"
    );
    let (_, v) = see(&sv, &t);
    assert_eq!(
        (&v["body"], &v["state"], &v["round"]),
        (&json!("Bluer"), &json!("pending"), &json!(2))
    );
    let (_, v) = say(&sv, &t, json!({"answer": "approve", "round": 2}));
    assert_eq!(v["state"], "approved", "{v}");
    // A yes stands; words can follow.
    assert_eq!(
        say(&sv, &t, json!({"answer": "not_yet", "round": 2})).0,
        400
    );
    assert_eq!(say(&sv, &t, json!({"text": "Lovely", "round": 2})).0, 200);
    let l = ok(
        &aiko,
        json!({"action": "client_approvals", "state": "approved"}),
    )["approvals"][0]
        .clone();
    let what: Vec<&str> = l["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["what"].as_str().unwrap())
        .collect();
    assert_eq!(
        what,
        ["asked", "declined", "reply", "again", "approved", "reply"]
    );
    assert_eq!((&l["changed"], &l["late"]), (&json!(false), &json!(false)));

    // One reminder the day before it is due, a day after the last mail.
    sv.exec(
        "UPDATE srv_client_approvals SET state = 'pending', mailed_at = 1 WHERE state = 'approved'",
    );
    let run = || {
        sv.srv
            .with_store(|s| {
                blastfurnace_server::client_approvals::remind_due(
                    &sv.srv,
                    s,
                    blastfurnace_proto::now_ms(),
                )
            })
            .unwrap()
    };
    assert_eq!((run(), run()), (1, 0));

    // From Basecamp: kept once, marked, with no link or mail.
    let b = blastfurnace_server::client_approvals::Brought {
        id: "ca_bc_1".into(),
        space: space.as_str().unwrap().into(),
        post: post.as_str().unwrap().into(),
        client_name: "Yui".into(),
        state: "approved".into(),
        asked_by: "Hana".into(),
        asked_at: 1_600_000_000_000,
        answered_at: Some(1_600_000_100_000),
        from: "Basecamp".into(),
        notes: vec![blastfurnace_server::client_approvals::BroughtNote {
            at: 1_600_000_100_000,
            client: true,
            name: "Yui".into(),
            what: "approved".into(),
            text: "Yes".into(),
        }],
        ..Default::default()
    };
    let bring = || {
        sv.srv
            .with_store(|s| blastfurnace_server::client_approvals::bring(&sv.srv, s, &b))
            .unwrap()
    };
    assert_eq!((bring(), bring()), (true, false));
    let all = ok(&ken, json!({"action": "client_approvals", "post": post}));
    let x = all["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "ca_bc_1")
        .unwrap()
        .clone();
    assert_eq!(
        (
            &x["brought"]["from"],
            &x["asked_by"]["name"],
            &x["notes"][0]["text"]
        ),
        (&json!("Basecamp"), &json!("Hana"), &json!("Yes"))
    );
    assert!(err(
        &aiko,
        json!({"action": "client_approval_do", "id": "ca_bc_1", "do": "link"})
    )
    .to_string()
    .contains("brought"));
}

fn sv_file(c: &crate::Client, post: &Value) -> String {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("logo.txt");
    std::fs::write(&p, "a logo").unwrap();
    let f = ok(
        c,
        json!({"action": "file_upload", "local_file": p.to_str().unwrap()}),
    )["file"]
        .clone();
    ok(c, json!({"action": "attach", "post": post, "file": f}));
    f["id"].as_str().unwrap().to_string()
}
