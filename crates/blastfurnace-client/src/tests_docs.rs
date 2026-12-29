// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Docs & Files, end to end (feature `docs`): a real server, an admin, a
//! member and an outsider.

use crate::tests::{client, ok};
use crate::tests_projects::{register, setup};
use crate::Client;
use serde_json::{json, Value};

const GOOGLE: &str = "https://docs.google.com/document/d/1AbCdEf/edit";

fn err(c: &Client, r: Value) -> String {
    crate::tests::err(c, r).to_string()
}

fn sync(c: &Client) {
    ok(c, json!({"action": "sync"}));
}

fn put(dir: &tempfile::TempDir, name: &str, text: &str) -> String {
    let p = dir.path().join(name);
    std::fs::write(&p, text).unwrap();
    p.to_str().unwrap().to_string()
}

fn read(c: &Client, dir: &tempfile::TempDir, file: &Value) -> String {
    let to = dir.path().join("got.txt");
    let _ = std::fs::remove_file(&to);
    ok(
        c,
        json!({"action": "file_download", "file": file["id"], "to": to}),
    );
    std::fs::read_to_string(to).unwrap()
}

fn add(c: &Client, space: &str, extra: Value) -> String {
    let mut r = json!({"action": "doc_add", "space": space});
    for (k, v) in extra.as_object().unwrap() {
        r[k] = v.clone();
    }
    ok(c, r)["doc"].as_str().unwrap().to_string()
}

#[test]
fn links_say_where_they_lead() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let d = add(
        &ken,
        &space,
        json!({"url": GOOGLE, "folder": " Plans / 2027 /"}),
    );
    sync(&aiko);
    let all = ok(&aiko, json!({"action": "docs", "space": space}));
    assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
    let l = &all[0];
    assert_eq!(l["id"], json!(d));
    assert_eq!(l["kind"], "link");
    assert_eq!(l["url"], GOOGLE);
    assert_eq!(l["folder"], "Plans/2027");
    assert_eq!(l["service"]["id"], "google_docs");
    assert_eq!(l["name"], "Google Docs document");
    assert!(l["service"]["versions"]
        .as_str()
        .unwrap()
        .contains("version"));
    assert!(l["current"].is_null());

    // Anyone who may add may put it right; what is left out stays.
    ok(
        &aiko,
        json!({"action": "doc_edit", "doc": d, "name": "Launch plan"}),
    );
    sync(&ken);
    let l = ok(&ken, json!({"action": "doc", "doc": d}));
    assert_eq!(
        (&l["name"], &l["folder"]),
        (&json!("Launch plan"), &json!("Plans/2027"))
    );
    assert_eq!(l["updated_by"]["handle"], "aiko");
    assert_eq!(l["created_by"]["handle"], "ken");

    for bad in [
        "http://example.com/a",
        "javascript:alert(1)",
        "https://a:b@example.com/",
        "file:///etc/passwd",
    ] {
        let e = err(
            &ken,
            json!({"action": "doc_add", "space": space, "url": bad}),
        );
        assert!(e.contains("https://"), "{bad}: {e}");
    }
    assert!(err(
        &ken,
        json!({"action": "doc_version_add", "doc": d, "file": "f_x"})
    )
    .contains("link"));
    // Looking alike isn't being it.
    let p = ok(
        &ken,
        json!({"action": "doc_link", "url": "https://docs.google.com.example.net/document/d/1"}),
    );
    assert_eq!(p["service"]["id"], "other");

    // The member who added it, or an admin, deletes it.
    let mine = add(
        &aiko,
        &space,
        json!({"url": "https://www.dropbox.com/scl/fi/abc/Budget.xlsx?rlkey=1"}),
    );
    sync(&ken);
    assert!(err(&ken, json!({"action": "doc_delete", "doc": mine})).contains("admin"));
    ok(&aiko, json!({"action": "doc_delete", "doc": d}));
    sync(&ken);
    let left = ok(
        &ken,
        json!({"action": "docs", "space": space, "query": "dropbox budget"}),
    );
    assert_eq!(left.as_array().unwrap().len(), 1, "{left}");
    assert_eq!(left[0]["can_delete"], false);
    assert!(err(&ken, json!({"action": "doc", "doc": d})).contains("not found"));
}

#[test]
fn files_keep_their_versions() {
    let (url, _sd, dir, aiko, ken, space) = setup();
    let one = put(&dir, "plan.txt", "first words");
    let two = put(&dir, "plan-final.txt", "second words");
    let d = add(&aiko, &space, json!({"file": one, "note": "The plan"}));
    sync(&ken);
    ok(
        &ken,
        json!({"action": "doc_version_add", "doc": d, "file": two, "note": "Prices"}),
    );
    assert!(err(
        &ken,
        json!({"action": "doc_version_add", "doc": d, "file": two})
    )
    .contains("same as version 2"));
    sync(&aiko);
    let v = ok(&aiko, json!({"action": "doc", "doc": d}));
    assert_eq!(v["name"], "plan.txt");
    assert_eq!(v["versions"], 2);
    assert_eq!(v["bytes"], 23);
    assert_eq!(v["updated_by"]["handle"], "ken");
    let h = v["history"].as_array().unwrap();
    assert_eq!(
        (&h[0]["n"], &h[0]["note"], &h[0]["by"]["handle"]),
        (&json!(2), &json!("Prices"), &json!("ken"))
    );
    assert_eq!(h[0]["current"], true);
    assert_eq!(read(&aiko, &dir, &h[0]["file"]), "second words");
    assert_eq!(read(&ken, &dir, &h[1]["file"]), "first words");

    // Bringing the first back is a third version; the second stays.
    ok(
        &ken,
        json!({"action": "doc_restore", "doc": d, "version": h[1]["id"]}),
    );
    sync(&aiko);
    let v = ok(&aiko, json!({"action": "doc", "doc": d}));
    assert_eq!(v["current"]["n"], 3);
    assert_eq!(v["current"]["restores"], 1);
    assert_eq!(v["versions"], 3);
    assert_eq!(v["bytes"], 23, "the same file counts once");
    assert_eq!(read(&aiko, &dir, &v["current"]["file"]), "first words");

    // Not for people outside the space.
    let mia = client(&dir, "mia");
    register(&mia, &url, "mia");
    let to = dir.path().join("mia.txt");
    let e = err(
        &mia,
        json!({"action": "file_download", "file": h[1]["file"]["id"], "to": to}),
    );
    assert!(e.contains("not found"), "{e}");
    assert!(err(&mia, json!({"action": "doc", "doc": d})).contains("not found"));

    // A version goes by whoever made it, or an admin.
    assert!(err(
        &ken,
        json!({"action": "doc_delete", "doc": d, "version": h[1]["id"]})
    )
    .contains("admin"));
    ok(
        &ken,
        json!({"action": "doc_delete", "doc": d, "version": h[0]["id"]}),
    );
    sync(&aiko);
    let e = err(
        &aiko,
        json!({"action": "file_download", "file": h[0]["file"]["id"], "to": to}),
    );
    assert!(e.contains("not found"), "{e}");
    // The first version's file is still held, by versions 1 and 3.
    assert_eq!(read(&ken, &dir, &h[1]["file"]), "first words");

    // The whole file goes with every version.
    ok(&aiko, json!({"action": "doc_delete", "doc": d}));
    sync(&ken);
    assert_eq!(
        ok(&ken, json!({"action": "docs", "space": space})),
        json!([])
    );
    assert!(err(
        &ken,
        json!({"action": "file_download", "file": h[1]["file"]["id"], "to": to})
    )
    .contains("not found"));
}

#[test]
fn encrypted_spaces_take_links_only() {
    let (_url, _sd, dir, aiko, _ken, _space) = setup();
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let d = add(&aiko, &space, json!({"url": GOOGLE, "name": "Secret plan"}));
    let l = ok(&aiko, json!({"action": "doc", "doc": d}));
    assert_eq!(
        (&l["name"], &l["url"]),
        (&json!("Secret plan"), &json!(GOOGLE))
    );
    let f = put(&dir, "a.txt", "x");
    assert!(err(
        &aiko,
        json!({"action": "doc_add", "space": space, "file": f})
    )
    .contains("e2ee"));
}
