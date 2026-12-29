// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Docs & Files in the engine: who may do what, how versions count, and
//! that a delete takes the words out of the log on every copy.

use super::*;
use blastfurnace_proto::docs::DocKind;
use blastfurnace_proto::origin::Origin;
use blastfurnace_proto::FileRef;

const SP: &str = "s_t";

fn file(id: &str, name: &str) -> FileRef {
    FileRef {
        id: id.into(),
        name: name.into(),
        mime: "text/plain".into(),
        size: 5,
        sha256: "ab".repeat(32),
        width: None,
        height: None,
    }
}

fn set(doc: &str, kind: DocKind, name: &str, url: Option<&str>) -> Op {
    Op::DocSet {
        doc: doc.into(),
        doc_kind: kind,
        name: name.into(),
        url: url.map(str::to_string),
        note: "hushnote".into(),
        folder: "hushfolder".into(),
        post: None,
        from: None,
    }
}

fn ver(doc: &str, id: &str, f: &str, restores: Option<&str>) -> Op {
    Op::DocVersion {
        doc: doc.into(),
        version: id.into(),
        file: file(f, "hushfile.txt"),
        note: "hushwhy".into(),
        restores: restores.map(str::to_string),
        from: None,
    }
}

fn del(id: &str) -> Op {
    Op::Delete { target: id.into() }
}

/// Aiko owns the space, Ken and Yuki are members, Gus a guest; Mia isn't in it.
fn team() -> (Store, [User; 5]) {
    let mut s = Store::memory().unwrap();
    let us = ["aiko", "ken", "yuki", "gus", "mia"].map(|h| User::new(&s, h));
    space(&mut s, &us[0], SP);
    for (u, role) in [
        (&us[1], Role::Member),
        (&us[2], Role::Member),
        (&us[3], Role::Guest),
    ] {
        s.host_apply(&us[0].ev(
            SP,
            Op::MemberSet {
                account: u.id.clone(),
                role,
            },
        ))
        .unwrap();
    }
    (s, us)
}

fn no(s: &mut Store, u: &User, op: Op, why: &str) {
    let e = s.host_apply(&u.ev(SP, op)).unwrap_err().to_string();
    assert!(e.contains(why), "{e} (wanted {why})");
}

fn yes(s: &mut Store, u: &User, op: Op) {
    s.host_apply(&u.ev(SP, op)).unwrap();
}

#[test]
fn versions_count_up_and_come_back() {
    let (mut s, [aiko, ken, yuki, _gus, mia]) = team();
    yes(&mut s, &ken, set("dc_1", DocKind::File, "Plan", None));
    assert!(
        s.docs(&ken.id, SP).unwrap().is_empty(),
        "nothing to open yet"
    );
    yes(&mut s, &ken, ver("dc_1", "dv_1", "f_1", None));
    yes(&mut s, &yuki, ver("dc_1", "dv_2", "f_2", None));
    no(&mut s, &yuki, ver("dc_1", "dv_2", "f_3", None), "already");
    no(
        &mut s,
        &yuki,
        ver("dc_9", "dv_3", "f_3", None),
        "no such file",
    );
    no(
        &mut s,
        &yuki,
        ver("dc_1", "dv_3", "f_3", Some("dv_1")),
        "keeps its file",
    );
    no(
        &mut s,
        &yuki,
        ver("dc_1", "dv_3", "f_3", Some("dv_9")),
        "no such version",
    );
    no(&mut s, &mia, ver("dc_1", "dv_3", "f_3", None), "");
    no(
        &mut s,
        &yuki,
        set("dc_1", DocKind::Link, "x", Some("https://a.example/")),
        "become",
    );
    yes(&mut s, &yuki, ver("dc_1", "dv_3", "f_1", Some("dv_1")));
    let (d, v) = s.doc(&aiko.id, "dc_1").unwrap();
    assert_eq!((d.versions, d.bytes), (3, 10));
    assert_eq!(v.iter().map(|x| x.n).collect::<Vec<_>>(), [3, 2, 1]);
    assert_eq!(v[0].restores, Some(1));
    assert!(s.doc(&mia.id, "dc_1").is_err() && s.docs(&mia.id, SP).is_err());

    // Every version's file may be read by the space, and by no one else.
    assert!(s.file_readable(&aiko.id, "f_2").unwrap());
    assert!(!s.file_readable(&mia.id, "f_2").unwrap());

    // A deleted version's number isn't used again, and it can't come back.
    no(&mut s, &ken, del("dv_2"), "whoever added it");
    yes(&mut s, &yuki, del("dv_2"));
    assert!(!s.file_readable(&aiko.id, "f_2").unwrap());
    assert!(s.file_ever_attached("f_2").unwrap());
    no(
        &mut s,
        &ken,
        ver("dc_1", "dv_4", "f_2", Some("dv_2")),
        "any more",
    );
    yes(&mut s, &aiko, del("dv_3"));
    no(&mut s, &aiko, del("dv_1"), "only version");
    yes(&mut s, &ken, ver("dc_1", "dv_4", "f_4", None));
    assert_eq!(s.doc(&aiko.id, "dc_1").unwrap().1[0].n, 4);

    no(&mut s, &yuki, del("dc_1"), "whoever added it");
    yes(&mut s, &aiko, del("dc_1"));
    assert!(!s.file_readable(&aiko.id, "f_4").unwrap());
    no(
        &mut s,
        &ken,
        set("dc_1", DocKind::File, "Back", None),
        "deleted",
    );
    no(&mut s, &ken, ver("dc_1", "dv_5", "f_5", None), "deleted");
}

#[test]
fn a_link_has_no_versions_here() {
    let (mut s, [_aiko, ken, _yuki, ..]) = team();
    let url = "https://www.dropbox.com/scl/fi/a/b.pdf";
    yes(
        &mut s,
        &ken,
        set("dc_1", DocKind::Link, "Contract", Some(url)),
    );
    no(
        &mut s,
        &ken,
        ver("dc_1", "dv_1", "f_1", None),
        "a link has no versions",
    );
    let d = &s.docs(&ken.id, SP).unwrap()[0];
    assert_eq!(d.service.as_ref().unwrap().id, "dropbox");
    assert!(d.can_delete);
}

#[test]
fn a_delete_takes_the_words_out_everywhere() {
    let (mut s, [aiko, ken, ..]) = team();
    let url = "https://hushhost.example/hushpath";
    yes(
        &mut s,
        &ken,
        set("dc_l", DocKind::Link, "hushlink", Some(url)),
    );
    yes(&mut s, &ken, set("dc_f", DocKind::File, "hushname", None));
    yes(&mut s, &ken, ver("dc_f", "dv_1", "f_1", None));
    yes(&mut s, &ken, ver("dc_f", "dv_2", "f_2", None));
    let before = s.space_events(SP, 0, 100).unwrap();

    // A copy that already had them loses them when the delete arrives.
    let mut old = replica_of(&s);
    for e in &before {
        old.replica_apply(e).unwrap();
    }
    assert_eq!(old.docs(&aiko.id, SP).unwrap().len(), 2);

    yes(&mut s, &ken, del("dv_1"));
    yes(&mut s, &ken, del("dc_f"));
    yes(&mut s, &aiko, del("dc_l"));
    let log = s.space_events(SP, 0, 100).unwrap();
    let hush = |s: &Store| {
        serde_json::to_string(&s.space_events(SP, 0, 100).unwrap())
            .unwrap()
            .matches("hush")
            .count()
    };
    assert_eq!(hush(&s), 0);
    for e in &log[before.len()..] {
        old.replica_apply(e).unwrap();
    }
    assert_eq!(hush(&old), 0);

    // A new copy takes the emptied entries, and ends the same.
    let mut new = replica_of(&s);
    for e in &log {
        new.replica_apply(e).unwrap();
    }
    assert!(new.unconfirmed_redactions().unwrap().is_empty());
    for r in [&old, &new] {
        assert!(r.docs(&aiko.id, SP).unwrap().is_empty());
        assert!(!r.file_readable(&aiko.id, "f_1").unwrap());
    }

    // Words slipped into an emptied entry are refused.
    let i = log
        .iter()
        .position(|e| e.redacted && matches!(e.event.event.op, Op::DocSet { .. }))
        .unwrap();
    let mut forged = log[i].clone();
    if let Op::DocSet { note, .. } = &mut forged.event.event.op {
        *note = "from the host".into();
    }
    let mut r = replica_of(&s);
    for e in &log[..i] {
        r.replica_apply(e).unwrap();
    }
    assert!(r.replica_apply(&forged).is_err());
}

#[test]
fn what_an_integration_brings_keeps_its_people_and_dates() {
    let (mut s, [aiko, ken, yuki, ..]) = team();
    let bot = User::new(&s, "bot");
    yes(
        &mut s,
        &aiko,
        Op::MemberSet {
            account: bot.id.clone(),
            role: Role::Agent,
        },
    );
    yes(&mut s, &ken, post("p_1", "The plan"));
    let from = |person: Option<&User>, at: i64| {
        Some(Origin {
            person: person.map(|u| u.id.clone()),
            name: "hushperson".into(),
            at,
            url: Some("https://3.basecamp.example/hushurl".into()),
        })
    };
    let doc = |p: Option<&str>, f: Option<Origin>| {
        let mut o = set("dc_1", DocKind::File, "Plan", None);
        if let Op::DocSet { post, from, .. } = &mut o {
            *post = p.map(str::to_string);
            *from = f;
        }
        o
    };
    let version = |id: &str, file: &str, f: Option<Origin>| {
        let mut o = ver("dc_1", id, file, None);
        if let Op::DocVersion { from, .. } = &mut o {
            *from = f;
        }
        o
    };
    no(&mut s, &ken, doc(None, from(None, 5)), "integration");
    no(
        &mut s,
        &bot,
        doc(Some("p_9"), from(None, 5)),
        "no such post",
    );
    yes(&mut s, &bot, doc(Some("p_1"), from(None, 5)));
    yes(&mut s, &bot, version("dv_1", "f_1", from(None, 5)));
    yes(&mut s, &bot, version("dv_2", "f_2", from(Some(&ken), 9)));
    no(
        &mut s,
        &yuki,
        version("dv_3", "f_3", from(None, 5)),
        "integration",
    );

    let (d, v) = s.doc(&ken.id, "dc_1").unwrap();
    assert_eq!(
        (d.created_by.name.as_str(), d.created_at),
        ("hushperson", 5)
    );
    assert_eq!(
        (d.updated_by.id.as_str(), d.updated_at),
        (ken.id.as_str(), 9)
    );
    assert_eq!(d.post.as_deref(), Some("p_1"));
    assert_eq!(v[1].by.name, "hushperson");
    assert_eq!(v[0].brought.as_ref().unwrap().by, bot.id);
    // An integration's word doesn't make Ken the one who may delete it.
    assert!(!d.can_delete);
    no(&mut s, &ken, del("dv_2"), "whoever added it");

    // An owner can't either, unless it is the server's own account.
    no(
        &mut s,
        &aiko,
        version("dv_3", "f_3", from(None, 5)),
        "integration",
    );

    // Changed by someone here, it still says where it came from.
    yes(&mut s, &yuki, doc(Some("p_1"), None));
    let (d, _) = s.doc(&ken.id, "dc_1").unwrap();
    assert_eq!(
        (d.created_at, d.updated_by.id.as_str()),
        (5, yuki.id.as_str())
    );
    assert!(d.brought.is_some());
    // Its post gone, the file stays and can still be changed.
    yes(&mut s, &ken, del("p_1"));
    yes(&mut s, &yuki, doc(Some("p_1"), None));
    assert_eq!(s.doc(&ken.id, "dc_1").unwrap().0.post, None);

    yes(&mut s, &bot, del("dc_1"));
    let log = s.space_events(SP, 0, 100).unwrap();
    assert!(!serde_json::to_string(&log).unwrap().contains("hush"));
    let mut new = replica_of(&s);
    for e in &log {
        new.replica_apply(e).unwrap();
    }
    assert!(new.docs(&ken.id, SP).unwrap().is_empty());
}

#[test]
fn the_servers_own_account_brings_things_into_a_space_it_owns() {
    let mut s = Store::memory().unwrap();
    let bot = User::new(&s, "furnace");
    s.meta_set(INTEGRATION_KEY, &bot.id).unwrap();
    space(&mut s, &bot, SP);
    let mut o = set("dc_1", DocKind::Link, "Plan", Some("https://a.example/"));
    if let Op::DocSet { from, .. } = &mut o {
        *from = Some(Origin {
            person: None,
            name: "Hanako".into(),
            at: 5,
            url: None,
        });
    }
    yes(&mut s, &bot, o);
    let d = &s.docs(&bot.id, SP).unwrap()[0];
    assert_eq!((d.created_by.name.as_str(), d.created_at), ("Hanako", 5));
}
