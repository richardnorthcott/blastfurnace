// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The iMessage bridge against a stand-in for Messages' database and a
//! sender that only records: nothing here touches Messages.

use crate::imessage::{self, Options, Sender, State};
use crate::tests::{client, ok, start_server};
use rusqlite::Connection;
use serde_json::json;
use std::path::Path;

const PW: &str = "correct horse battery";
const APPLE_EPOCH: i64 = 978_307_200;

#[derive(Default)]
struct Recorder(Vec<(String, String)>);

impl Sender for Recorder {
    fn send_text(&mut self, chat: &str, text: &str) -> anyhow::Result<()> {
        self.0.push((chat.into(), text.into()));
        Ok(())
    }
    fn send_file(&mut self, chat: &str, file: &Path) -> anyhow::Result<()> {
        self.0.push((
            chat.into(),
            format!("file:{}", file.file_name().unwrap().to_string_lossy()),
        ));
        Ok(())
    }
}

fn messages_db(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE chat(ROWID INTEGER PRIMARY KEY, guid TEXT, chat_identifier TEXT, display_name TEXT, service_name TEXT);
         CREATE TABLE handle(ROWID INTEGER PRIMARY KEY, id TEXT);
         CREATE TABLE message(ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT, attributedBody BLOB, handle_id INTEGER,
                              is_from_me INTEGER, date INTEGER, associated_message_type INTEGER DEFAULT 0, item_type INTEGER DEFAULT 0);
         CREATE TABLE chat_message_join(chat_id INTEGER, message_id INTEGER);
         CREATE TABLE attachment(ROWID INTEGER PRIMARY KEY, filename TEXT);
         CREATE TABLE message_attachment_join(message_id INTEGER, attachment_id INTEGER);
         INSERT INTO chat VALUES (1, 'iMessage;-;+819011112222', '+819011112222', '', 'iMessage');
         INSERT INTO chat VALUES (2, 'iMessage;-;other@example.com', 'other@example.com', '', 'iMessage');
         INSERT INTO handle VALUES (1, '+819011112222'), (2, 'other@example.com');",
    )
    .unwrap();
    c
}

fn add(
    c: &Connection,
    chat: i64,
    handle: i64,
    me: bool,
    text: Option<&str>,
    body: Option<Vec<u8>>,
    kind: i64,
) -> i64 {
    let now_ns = (blastfurnace_proto::now_ms() / 1000 - APPLE_EPOCH) * 1_000_000_000;
    c.execute(
        "INSERT INTO message(guid, text, attributedBody, handle_id, is_from_me, date, associated_message_type) VALUES ('g', ?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![text, body, handle, me as i64, now_ns, kind],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    c.execute("INSERT INTO chat_message_join VALUES (?1, ?2)", [chat, id])
        .unwrap();
    id
}

/// An NSAttributedString archive with `s` in it, as newer macOS keeps it.
fn archived(s: &str) -> Vec<u8> {
    let mut b = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
    if s.len() < 0x80 {
        b.push(s.len() as u8);
    } else {
        b.push(0x81);
        b.extend((s.len() as u16).to_le_bytes());
    }
    b.extend(s.as_bytes());
    b.extend(b"\x86\x84\x02iI\x01");
    b
}

#[test]
fn words_come_from_text_or_the_archive() {
    assert_eq!(imessage::words(Some("hi".into()), None), "hi");
    assert_eq!(
        imessage::words(None, Some(archived("こんにちは @everyone"))),
        "こんにちは @everyone"
    );
    let long = "x".repeat(300);
    assert_eq!(
        imessage::words(Some(String::new()), Some(archived(&long))),
        long
    );
    assert_eq!(imessage::words(None, Some(b"garbage".to_vec())), "");
}

#[test]
fn imessage_both_ways_only_for_its_owner() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let mdir = tempfile::tempdir().unwrap();
    let db_path = mdir.path().join("chat.db");
    let w = messages_db(&db_path);
    let photo = mdir.path().join("IMG_0001.jpg");
    std::fs::write(
        &photo,
        blastfurnace_proto::avatar::samples::jpeg(40, 30, ""),
    )
    .unwrap();
    add(&w, 1, 1, false, Some("Dinner at 7? @everyone"), None, 0);
    let pic = add(&w, 1, 1, false, None, Some(archived("\u{fffc}")), 0);
    w.execute(
        "INSERT INTO attachment VALUES (1, ?1)",
        [photo.to_string_lossy()],
    )
    .unwrap();
    w.execute("INSERT INTO message_attachment_join VALUES (?1, 1)", [pic])
        .unwrap();
    add(
        &w,
        1,
        1,
        false,
        Some("Loved \u{201c}Dinner\u{201d}"),
        None,
        2000,
    );
    add(&w, 2, 2, false, None, Some(archived("not this chat")), 0);

    let db = imessage::open_db(&db_path).unwrap();
    let mut st = State::default();
    let opts = Options {
        chats: vec!["+819011112222".into()],
        since_days: 3,
        send: true,
    };
    let mut out = Recorder::default();
    let p = imessage::pass(&aiko, &db, &mut st, &opts, &mut out).unwrap();
    assert_eq!((p.copied, p.skipped, p.sent), (2, 1, 0), "{p:?}");
    let post = st.posts["iMessage;-;+819011112222"].clone();
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let bodies: Vec<String> = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(bodies[0], "**+819011112222**\n> Dinner at 7? @everyone");
    let files = ok(&aiko, json!({"action": "attachments", "post": post}));
    assert_eq!(files["files"][0]["file"]["name"], "IMG_0001.jpg", "{files}");
    // Quoted: nobody was called.
    assert!(!tree.to_string().contains("\"mentions\":[\"everyone\""));
    // Nothing of its own goes back out.
    assert!(out.0.is_empty());

    // Aiko answers in Blastfurnace: it goes to that chat, once.
    ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Yes, see you then"}),
    );
    let p = imessage::pass(&aiko, &db, &mut st, &opts, &mut out).unwrap();
    assert_eq!(p.sent, 1);
    assert_eq!(
        out.0,
        vec![(
            "iMessage;-;+819011112222".to_string(),
            "Yes, see you then".to_string()
        )]
    );
    // Messages keeps its own copy of what was sent: not copied back.
    add(&w, 1, 0, true, Some("Yes, see you then"), None, 0);
    // What she sends from her iPhone is copied, as hers.
    add(&w, 1, 0, true, Some("Running late"), None, 0);
    let p = imessage::pass(&aiko, &db, &mut st, &opts, &mut out).unwrap();
    assert_eq!((p.copied, p.sent), (1, 0), "{p:?}");
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let last = tree["comments"].as_array().unwrap().last().unwrap()["body"].clone();
    assert_eq!(last, "**You**\n> Running late");
    assert_eq!(out.0.len(), 1);

    // The state survives a restart.
    let sp = mdir.path().join("imessage.json");
    st.save(&sp).unwrap();
    let back = State::load(&sp).unwrap();
    assert_eq!(back.posts, st.posts);
    assert_eq!(back.last_row, st.last_row);
}
