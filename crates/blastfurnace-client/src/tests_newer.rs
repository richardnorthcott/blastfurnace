// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! An app meets events made by a newer version: it keeps syncing, says how
//! many it can't read, and catches up once it is updated (spec §4.7).

use crate::tests::{client, ok, start_server, tiny_server, Handler};
use crate::Client;
use blastfurnace_engine::kept::From;
use blastfurnace_engine::Store;
use blastfurnace_proto::newer::sign_raw;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "a long enough password";

/// Log entries to answer with in place of the server's, by seq.
type Swaps = Arc<Mutex<BTreeMap<i64, Value>>>;

/// Something that passes everything on to `url`, but answers with other log
/// entries where told to: a server with a newer app's events in its log, or
/// a dishonest one.
fn host_with(url: &str) -> (String, Swaps) {
    let swaps: Swaps = Default::default();
    let (url, s) = (url.to_string(), swaps.clone());
    let h: Arc<Handler> = Arc::new(move |method, path, headers, body| {
        let mut r = crate::tests::http()
            .request(method.parse().unwrap(), format!("{url}{path}"))
            .body(body.to_vec());
        for (k, v) in headers {
            if !matches!(k.as_str(), "host" | "content-length" | "connection") {
                r = r.header(k, v);
            }
        }
        let r = r.send().unwrap();
        let code = r.status().as_u16();
        let hs = r
            .headers()
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "content-length" | "connection" | "transfer-encoding"
                )
            })
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let text = r.text().unwrap();
        let Ok(mut v) = serde_json::from_str::<Value>(&text) else {
            return (code, hs, text);
        };
        let swaps = s.lock().unwrap();
        if let Some(entries) = v.get_mut("entries").and_then(Value::as_array_mut) {
            for e in entries {
                if let Some(x) = e["seq"].as_i64().and_then(|n| swaps.get(&n)) {
                    *e = x.clone();
                }
            }
        }
        (code, hs, v.to_string())
    });
    (tiny_server(h), swaps)
}

fn register(c: &Client, url: &str, handle: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": PASSWORD}),
    );
}

/// The seq of the last entry `c` holds.
fn last(c: &Client) -> i64 {
    c.with_store(|s| s.last_seq()).unwrap()
}

/// An event by `c`'s person and device with any op at all.
fn signed_by(c: &Client, space: &str, op: Value) -> Value {
    let sess = c.session().unwrap().unwrap();
    sign_raw(
        json!({"v": 1, "space": space, "author": sess.account, "device": sess.device,
               "ts": blastfurnace_proto::now_ms(), "op": op}),
        &c.device_key().unwrap(),
    )
}

fn sync(c: &Client) -> Value {
    ok(c, json!({"action": "sync"}))
}

fn id(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_else(|| panic!("{v}")).to_string()
}

fn warnings(c: &Client) -> i64 {
    ok(c, json!({"action": "status"}))["security_warnings"]
        .as_i64()
        .unwrap()
}

/// Makes `c` an older app (see `Client::older`), or the current one again.
fn version(c: &Client, older: Option<fn(&Value) -> Option<bool>>) {
    *c.older.lock().unwrap() = older;
}

/// Everything `c`'s copy made of the log, table by table.
fn held(c: &Client) -> BTreeMap<String, Vec<String>> {
    c.with_store(|s| {
        let mut out = BTreeMap::new();
        for t in Store::space_tables() {
            // What only a device knows, not the log.
            if t == "readstate" || t == "opened" || t.starts_with("kept") {
                continue;
            }
            let mut st = s.conn().prepare(&format!("SELECT * FROM {t}"))?;
            let cols: Vec<String> = st.column_names().map(str::to_string).collect();
            let mut rows: Vec<String> = st
                .query_map([], |r| {
                    let mut v = vec![];
                    for (i, c) in cols.iter().enumerate() {
                        // When this device got it.
                        if c != "received" {
                            v.push(format!("{c}={:?}", r.get::<_, rusqlite::types::Value>(i)?));
                        }
                    }
                    Ok(v.join(" "))
                })?
                .collect::<Result<_, _>>()?;
            rows.sort();
            out.insert(t.to_string(), rows);
        }
        Ok(out)
    })
    .unwrap()
}

/// `c` holds exactly what a device that signs in now does.
#[track_caller]
fn same_as_fresh(c: &Client, url: &str, dir: &tempfile::TempDir, handle: &str) {
    let name = format!("fresh-{}", blastfurnace_proto::new_id("x"));
    let fresh = client(dir, &name);
    ok(
        &fresh,
        json!({"action": "sign_in", "server": url, "handle": handle, "password": PASSWORD}),
    );
    sync(&fresh);
    let (a, b) = (held(c), held(&fresh));
    for (t, rows) in &b {
        let only = |x: &Vec<String>, y: &Vec<String>| -> Vec<String> {
            x.iter().filter(|r| !y.contains(r)).cloned().collect()
        };
        assert!(
            &a[t] == rows,
            "table {t}: only here {:#?}, only fresh {:#?}",
            only(&a[t], rows),
            only(rows, &a[t])
        );
    }
    assert_eq!(sync(c)["needs_newer"], 0);
    assert_eq!(warnings(c), 0);
    assert_eq!(warnings(&fresh), 0);
}

/// Aiko and Ken in a closed space; Ken talks to `host_with`'s address.
struct Two {
    real: String,
    swaps: Swaps,
    _sd: tempfile::TempDir,
    dir: tempfile::TempDir,
    aiko: Client,
    ken: Client,
    space: String,
}

fn two(e2ee: bool) -> Two {
    let (real, _sd) = start_server();
    let (url, swaps) = host_with(&real);
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken) = (client(&dir, "aiko"), client(&dir, "ken"));
    register(&aiko, &real, "aiko");
    register(&ken, &url, "ken");
    let space = new_space(&aiko, "Foundry", e2ee);
    sync(&aiko);
    sync(&ken);
    Two {
        real,
        swaps,
        _sd,
        dir,
        aiko,
        ken,
        space,
    }
}

/// A closed space of Aiko's with Ken in it.
fn new_space(aiko: &Client, name: &str, e2ee: bool) -> String {
    let space = id(
        &ok(
            aiko,
            json!({"action": "create_space", "name": name, "kind": "closed", "e2ee": e2ee}),
        ),
        "space",
    );
    ok(
        aiko,
        json!({"action": "add_member", "space": space, "handle": "ken", "role": "member"}),
    );
    space
}

impl Two {
    fn post(&self, title: &str) -> String {
        id(
            &ok(
                &self.aiko,
                json!({"action": "post", "space": self.space, "title": title, "body": "about it"}),
            ),
            "post",
        )
    }

    fn comment(&self, post: &str, parent: Option<&str>, body: &str) -> String {
        id(
            &ok(
                &self.aiko,
                json!({"action": "comment", "post": post, "parent": parent, "body": body}),
            ),
            "comment",
        )
    }

    /// Ken's host answers with `entry` in place of the last one.
    fn swap_last(&self, entry: impl Fn(Value) -> Value) -> i64 {
        sync(&self.aiko);
        let seq = last(&self.aiko);
        let e = self
            .aiko
            .with_store(|s| Ok(s.space_events(&self.space, seq - 1, 1)?.remove(0)))
            .unwrap();
        let e = entry(serde_json::to_value(e).unwrap());
        self.swaps.lock().unwrap().insert(seq, e);
        seq
    }

    fn future(&self, op: Value) -> i64 {
        self.swap_last(
            |e| json!({"seq": e["seq"], "event": signed_by(&self.aiko, &self.space, op.clone())}),
        )
    }
}

/// Ken's app is older than Aiko's: the log holds an op kind his doesn't
/// know, with ordinary posts around it.
#[test]
fn an_unknown_kind_does_not_stop_the_sync() {
    let t = two(false);
    t.post("Before");
    t.post("Taken");
    let seq = t.future(json!({"kind": "hologram_set", "hologram": "h_1", "title": "Furnace"}));
    t.post("After");

    let r = sync(&t.ken);
    assert_eq!(r["applied"], 2, "{r}");
    assert_eq!(r["needs_newer"], 1, "{r}");
    let st = ok(&t.ken, json!({"action": "status"}));
    assert_eq!(
        st["needs_newer_about"]["text"],
        "1 item needs a newer version of Blastfurnace."
    );
    assert_eq!(st["needs_newer_about"]["spaces"][0]["name"], "Foundry");
    assert_eq!(st["security_warnings"], 0, "{st}");
    let feed = ok(&t.ken, json!({"action": "feed"})).to_string();
    assert!(feed.contains("Before") && feed.contains("After"), "{feed}");
    // Kept as it came.
    let k = t.ken.with_store(|s| s.next_kept(None, 0)).unwrap().unwrap();
    assert_eq!(k.head.seq, seq);
    assert_eq!(k.entry.as_ref(), t.swaps.lock().unwrap().get(&seq));
    assert_eq!(sync(&t.ken)["needs_newer"], 1);

    // Members this version doesn't know, in a kind it does: the same.
    let p = t.post("Taken too");
    t.future(
        json!({"kind": "post_create", "post": p, "title": "x", "body": "",
        "post_type": "discussion", "no_bump": false, "aura": "red"}),
    );
    let r = sync(&t.ken);
    assert_eq!(
        (&r["needs_newer"], &r["applied"]),
        (&json!(2), &json!(0)),
        "{r}"
    );
    // A comment on that post waits for it, and is no cause for alarm.
    t.comment(&p, None, "On the aura");
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 3, "{r}");
    assert_eq!(r["needs_newer_about"]["waiting"], 1, "{r}");
    assert_eq!(warnings(&t.ken), 0);

    // Leaving the space takes the kept ones too.
    ok(
        &t.aiko,
        json!({"action": "remove_member", "space": t.space, "handle": "ken"}),
    );
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 0, "{r}");
    for (table, rows) in held(&t.ken) {
        assert!(
            rows.iter().all(|r| !r.contains(&t.space)),
            "{table}: {rows:?}"
        );
    }
}

/// A host that alters entries can't pass that off as "a newer version".
#[test]
fn mangled_entries_are_refused_or_flagged() {
    let t = two(false);
    // A known kind with a changed word: refused, as ever, and not kept.
    t.post("Pay Aiko");
    t.swap_last(|mut e| {
        e["event"]["event"]["op"]["title"] = json!("Pay Mallory");
        e
    });
    let r = sync(&t.ken);
    assert_eq!((&r["needs_newer"], warnings(&t.ken)), (&json!(0), 1), "{r}");
    // With a member added, so that it also looks new: refused.
    t.post("Two");
    t.swap_last(|mut e| {
        e["event"]["event"]["op"]["title"] = json!("Three");
        e["event"]["event"]["op"]["aura"] = json!("red");
        e
    });
    let r = sync(&t.ken);
    assert_eq!((&r["needs_newer"], warnings(&t.ken)), (&json!(0), 2), "{r}");
    // With a value of the wrong type: refused.
    t.post("Three");
    t.swap_last(|mut e| {
        e["event"]["event"]["op"]["title"] = json!(3);
        e
    });
    let r = sync(&t.ken);
    assert_eq!((&r["needs_newer"], warnings(&t.ken)), (&json!(0), 3), "{r}");
    // Its kind renamed to one nobody knows, to hide it: kept, counted, and
    // said to be unchecked.
    t.post("Hide me");
    t.swap_last(|mut e| {
        e["event"]["event"]["op"]["kind"] = json!("hologram_set");
        e
    });
    let r = sync(&t.ken);
    assert_eq!((&r["needs_newer"], warnings(&t.ken)), (&json!(1), 4), "{r}");
    let about = &r["needs_newer_about"];
    assert_eq!(about["unchecked"], 1, "{r}");
    assert!(
        about["text"].as_str().unwrap().contains("can't be checked"),
        "{r}"
    );
    // Junk the author didn't sign changes nothing (it never did).
    t.post("Plain");
    t.swap_last(|mut e| {
        e["event"]["event"]["op"]["junk"] = json!(1);
        e
    });
    let r = sync(&t.ken);
    assert_eq!((&r["applied"], warnings(&t.ken)), (&json!(1), 4), "{r}");
    // No seq, no entry at all: counted, and the rest goes on.
    t.post("Last");
    t.swap_last(|_| json!("what"));
    t.post("Really last");
    let r = sync(&t.ken);
    assert_eq!(r["applied"], 1, "{r}");
}

/// What Ken's older app can't read in the long story below.
fn no_polls_or_second_drafts(op: &Value) -> Option<bool> {
    if op["kind"] == "poll_set" || op["kind"] == "run_set" {
        return Some(false);
    }
    let words = format!("{}{}", op["title"], op["body"]);
    words.contains("second draft").then_some(true)
}

/// A story where later events depend on ones the older app couldn't read,
/// in ways that matter for the order: comment paths, edits, branches into
/// another space, deletes. After the update Ken's copy is the same, row by
/// row, as a device that signs in fresh.
#[test]
fn after_an_update_it_is_as_if_it_had_been_current_all_along() {
    let t = two(false);
    let other = new_space(&t.aiko, "Annex", false);
    let p = t.post("Plan");
    sync(&t.ken);
    ok(&t.ken, json!({"action": "mark_read", "post": p}));
    let before = ok(&t.ken, json!({"action": "feed"})).to_string();
    assert!(before.contains("Plan"));
    version(&t.ken, Some(no_polls_or_second_drafts));

    let c1 = t.comment(&p, None, "First");
    let hidden = t.comment(&p, None, "The second draft");
    let under = t.comment(&p, Some(&hidden), "Under the draft");
    let c3 = t.comment(&p, None, "Third");
    t.comment(&p, Some(&c3), "Under the third");
    // A branch into another space, of a thread partly unread.
    ok(
        &t.aiko,
        json!({"action": "branch", "post": p, "comment": hidden, "title": "Drafts", "space": other}),
    );
    ok(
        &t.aiko,
        json!({"action": "branch", "post": p, "comment": c3, "title": "Moved", "space": other, "move": true}),
    );
    ok(
        &t.aiko,
        json!({"action": "react", "target": hidden, "emoji": "👍"}),
    );
    ok(
        &t.aiko,
        json!({"action": "edit_comment", "comment": c1, "body": "First, edited"}),
    );
    let q = t.post("The second draft, as a post");
    let on_q = t.comment(&q, None, "About that @ken");
    ok(
        &t.aiko,
        json!({"action": "task", "post": q, "title": "Do it", "handle": "ken"}),
    );
    ok(
        &t.aiko,
        json!({"action": "poll_create", "space": t.space, "question": "Tea?", "options": ["yes", "no"]}),
    );
    t.comment(&p, None, "Last");

    let r = sync(&t.ken);
    assert!(r["needs_newer"].as_i64().unwrap() >= 6, "{r}");
    assert_eq!(warnings(&t.ken), 0);
    let tree = ok(&t.ken, json!({"action": "tree", "post": p})).to_string();
    assert!(
        tree.contains("First, edited") && tree.contains("Last"),
        "{tree}"
    );
    assert!(!tree.contains(&under), "{tree}");
    ok(&t.ken, json!({"action": "search", "query": "Plan"}));
    // The same version again changes nothing.
    assert_eq!(sync(&t.ken)["applied"], 0);

    version(&t.ken, None);
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 0, "{r}");
    assert!(r["notifications"].as_array().unwrap().is_empty(), "{r}");
    same_as_fresh(&t.ken, &t.real, &t.dir, "ken");
    // What was read stays read, and search finds what came late.
    let seen: i64 = t
        .ken
        .with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT seen_seq FROM readstate WHERE post = ?1",
                [&p],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(seen > 0);
    let hits = ok(&t.ken, json!({"action": "search", "query": "About that"}));
    assert!(hits.to_string().contains(&on_q), "{hits}");
}

/// A delete of something the app couldn't read takes its words off the
/// device at once, and the update ends up where everyone else is.
#[test]
fn deleting_something_unread_takes_its_words() {
    let t = two(false);
    version(&t.ken, Some(no_polls_or_second_drafts));
    let p = t.post("The second draft: salary xylophone");
    let c = t.comment(&p, None, "more of the xylophone");
    t.comment(&p, Some(&c), "and the xylophone again");
    let q = t.post("Kept post");
    let gone = t.comment(&q, None, "second draft with a xylophone");
    let stays = t.comment(&q, None, "another second draft, on paper");
    sync(&t.ken);
    let kept = |c: &Client| -> String {
        c.with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT coalesce(group_concat(entry), '') FROM kept",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    assert!(kept(&t.ken).contains("xylophone"));
    ok(&t.aiko, json!({"action": "delete", "target": p}));
    ok(&t.aiko, json!({"action": "delete", "target": gone}));
    let r = sync(&t.ken);
    let now = kept(&t.ken);
    assert!(!now.contains("xylophone"), "{now}");
    assert!(now.contains("on paper"), "{now}");
    // Still counted: nothing goes missing silently.
    assert!(r["needs_newer"].as_i64().unwrap() >= 5, "{r}");
    assert_eq!(warnings(&t.ken), 0);

    version(&t.ken, None);
    sync(&t.ken);
    let tree = ok(&t.ken, json!({"action": "tree", "post": q})).to_string();
    assert!(tree.contains(&stays), "{tree}");
    same_as_fresh(&t.ken, &t.real, &t.dir, "ken");
}

/// Cut off in the middle, the rebuilding is taken up again.
#[test]
fn a_replay_cut_short_goes_on() {
    let t = two(false);
    for i in 0..5 {
        t.post(&format!("Post {i}"));
    }
    sync(&t.ken);
    for from in [From::Log, From::Host] {
        t.ken
            .with_store(|s| s.begin_replay(&BTreeMap::from([(t.space.clone(), from)])))
            .unwrap();
        if from == From::Log {
            // Two of them back before it stopped.
            let mut after = 0;
            for _ in 0..4 {
                let k = t.ken.with_store(|s| s.next_replay(after)).unwrap().unwrap();
                after = k.head.seq;
                let e = serde_json::from_value(k.entry.unwrap()).unwrap();
                t.ken
                    .with_store(|s| s.replica_reapply(&e, None, true))
                    .unwrap();
            }
        }
        // Those in the queue are no news to the person.
        assert_eq!(ok(&t.ken, json!({"action": "status"}))["needs_newer"], 0);
        sync(&t.ken);
        assert!(t.ken.with_store(|s| s.replays()).unwrap().is_empty());
        same_as_fresh(&t.ken, &t.real, &t.dir, "ken");
    }
}

fn no_members(op: &Value) -> Option<bool> {
    (op["kind"] == "member_set" || op["kind"] == "member_remove").then_some(true)
}

/// Added to a space, taken out and added again, all unread: the space, with
/// its history, is there after the update.
#[test]
fn joining_unread_fetches_the_history_later() {
    let t = two(false);
    version(&t.ken, Some(no_members));
    let space = id(
        &ok(
            &t.aiko,
            json!({"action": "create_space", "name": "Annex", "kind": "closed"}),
        ),
        "space",
    );
    let post = |title: &str| {
        ok(
            &t.aiko,
            json!({"action": "post", "space": space, "title": title, "body": ""}),
        )
    };
    let add = || {
        ok(
            &t.aiko,
            json!({"action": "add_member", "space": space, "handle": "ken", "role": "member"}),
        )
    };
    post("Before Ken");
    add();
    post("With Ken");
    // Being in the space now, Ken's app gets its events, and shows them,
    // all but the one that put him there.
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 1, "{r}");
    ok(
        &t.aiko,
        json!({"action": "remove_member", "space": space, "handle": "ken"}),
    );
    post("While he was out");
    sync(&t.ken);
    add();
    post("Back again");
    sync(&t.ken);
    version(&t.ken, None);
    sync(&t.ken);
    let feed = ok(&t.ken, json!({"action": "feed"})).to_string();
    for title in ["Before Ken", "With Ken", "While he was out", "Back again"] {
        assert!(feed.contains(title), "{title}: {feed}");
    }
    same_as_fresh(&t.ken, &t.real, &t.dir, "ken");
}

/// The ordinary case next to that one: someone who left and came back gets
/// the whole history, their own leaving included.
#[test]
fn coming_back_to_a_space_brings_its_history() {
    let t = two(false);
    t.post("Before");
    sync(&t.ken);
    ok(
        &t.aiko,
        json!({"action": "remove_member", "space": t.space, "handle": "ken"}),
    );
    sync(&t.ken);
    t.post("Meanwhile");
    ok(
        &t.aiko,
        json!({"action": "add_member", "space": t.space, "handle": "ken", "role": "member"}),
    );
    t.post("After");
    sync(&t.ken);
    let feed = ok(&t.ken, json!({"action": "feed"})).to_string();
    for title in ["Before", "Meanwhile", "After"] {
        assert!(feed.contains(title), "{title}: {feed}");
    }
    same_as_fresh(&t.ken, &t.real, &t.dir, "ken");
}

fn no_tasks_or_commits(op: &Value) -> Option<bool> {
    (op["kind"] == "task_set" || op["kind"] == "mls_commit").then_some(op["kind"] == "mls_commit")
}

/// In an encrypted space, words are opened when they come, because keys
/// don't last: an update must not lose any.
#[test]
fn an_encrypted_space_keeps_its_words() {
    let t = two(true);
    let p = t.post("Sealed plan");
    t.comment(&p, None, "the tango starts at nine");
    sync(&t.ken);
    version(&t.ken, Some(no_tasks_or_commits));
    ok(
        &t.aiko,
        json!({"action": "task", "post": p, "title": "Buy a foxtrot record", "handle": "ken"}),
    );
    t.comment(&p, None, "right after the task");
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 1, "{r}");
    // The group moves on past what the old app could follow.
    let phone = client(&t.dir, "aiko-phone");
    ok(
        &phone,
        json!({"action": "sign_in", "server": t.real, "handle": "aiko", "password": PASSWORD}),
    );
    // Approved in Aiko's device log, so it joins the encrypted group.
    crate::tests_e2ee::approve(&t.aiko, &phone);
    sync(&t.aiko);
    sync(&phone);
    t.comment(&p, None, "in the new epoch: a waltz");
    // The comment is sealed for an epoch the old app's copy hasn't reached:
    // it waits for the commit.
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 3, "{r}");
    assert_eq!(r["needs_newer_about"]["waiting"], 1, "{r}");
    let tree = |c: &Client| ok(c, json!({"action": "tree", "post": p})).to_string();
    assert!(!tree(&t.ken).contains("waltz"));
    // As a library from before the words were kept by event.
    t.ken
        .with_store(|s| Ok(s.conn().execute("DELETE FROM opened", [])?))
        .unwrap();

    version(&t.ken, None);
    let r = sync(&t.ken);
    assert_eq!(r["needs_newer"], 0, "{r}");
    let now = tree(&t.ken);
    for words in ["tango", "right after the task", "waltz"] {
        assert!(now.contains(words), "{words}: {now}");
    }
    let tasks = ok(&t.ken, json!({"action": "tasks"})).to_string();
    assert!(tasks.contains("foxtrot"), "{tasks}");
    let hits = ok(&t.ken, json!({"action": "search", "query": "tango"}));
    assert!(hits.to_string().contains(&p), "{hits}");
    assert_eq!(warnings(&t.ken), 0);
    // Structure and words as Aiko's own device has them.
    let (a, k) = (held(&t.aiko), held(&t.ken));
    for table in ["posts", "comments", "tasks", "fts", "members", "mls_roster"] {
        assert_eq!(a[table], k[table], "table {table}");
    }
    // And Ken is still in the group.
    ok(
        &t.ken,
        json!({"action": "comment", "post": p, "body": "I can still dance"}),
    );
    sync(&t.aiko);
    assert!(tree(&t.aiko).contains("still dance"));
}

/// An app from before sandboxes and isolation: it knows neither op, and a
/// node's offer has members it doesn't.
fn no_isolation(op: &Value) -> Option<bool> {
    match op["kind"].as_str() {
        Some("run_sandbox" | "agent_policy_set") => Some(false),
        Some("node_set") => op.get("isolation").map(|_| true),
        _ => None,
    }
}

/// Agents' policies, nodes' isolation and what a run's node enforced, all
/// unread, are there after the update as on a fresh device; and leaving the
/// space takes them away.
#[test]
fn isolation_unread_is_there_after_the_update() {
    use blastfurnace_proto::policy::{Enforced, Level};
    let t = two(false);
    let builder = client(&t.dir, "builder");
    ok(
        &builder,
        json!({"action": "register", "server": t.real, "handle": "builder", "name": "Builder",
               "password": PASSWORD, "agent": true}),
    );
    sync(&t.aiko);
    ok(
        &t.aiko,
        json!({"action": "add_member", "space": t.space, "handle": "builder", "role": "agent"}),
    );
    sync(&t.ken);
    version(&t.ken, Some(no_isolation));
    ok(
        &t.aiko,
        json!({"action": "agent_policy_set", "agent": "@builder", "space": t.space,
               "network": "none", "max_minutes": 30}),
    );
    ok(
        &t.aiko,
        json!({"action": "offer_node", "name": "Mac", "runners": ["claude-code"], "space": t.space,
               "isolation": [{"level": "process", "backend": "sandbox-exec", "ready": true,
                              "gaps": [{"text": "disk: not capped", "reason": "it can't"}]}]}),
    );
    let started = ok(
        &t.aiko,
        json!({"action": "agent_start", "space": t.space, "ask": "x", "agents": ["builder"], "node": "here"}),
    );
    let run = started["runs"][0].as_str().unwrap().to_string();
    for state in ["running", "gone"] {
        t.aiko
            .submit_now(
                &t.space,
                blastfurnace_proto::Op::RunSandbox {
                    run: run.clone(),
                    sandbox: "iso_x".into(),
                    name: "This node".into(),
                    local: true,
                    state: state.into(),
                    ends_at: None,
                    skills: vec![],
                    left: None,
                    enforced: Some(Enforced::new(Level::Process, "sandbox-exec", "none")),
                    worktree: Some(blastfurnace_proto::RunWorktree {
                        kind: "clone".into(),
                        branch: "blastfurnace/x-1".into(),
                        base: "main".into(),
                        dirty: 0,
                        ahead: 1,
                        removed: false,
                    }),
                },
            )
            .unwrap();
    }
    let r = sync(&t.ken);
    assert!(r["needs_newer"].as_i64().unwrap() >= 4, "{r}");
    assert_eq!(warnings(&t.ken), 0);

    version(&t.ken, None);
    sync(&t.ken);
    let h = held(&t.ken);
    for table in ["agent_policies", "run_sandboxes"] {
        assert!(!h[table].is_empty(), "{table}");
    }
    assert!(
        h["run_sandboxes"]
            .iter()
            .any(|n| n.contains("blastfurnace/x-1")),
        "{:?}",
        h["run_sandboxes"]
    );
    assert!(
        h["nodes"].iter().any(|n| n.contains("disk: not capped")),
        "{:?}",
        h["nodes"]
    );
    same_as_fresh(&t.ken, &t.real, &t.dir, "ken");

    ok(
        &t.aiko,
        json!({"action": "remove_member", "space": t.space, "handle": "ken"}),
    );
    sync(&t.ken);
    for (table, rows) in held(&t.ken) {
        assert!(
            rows.iter().all(|r| !r.contains(&t.space)),
            "{table}: {rows:?}"
        );
    }
}
