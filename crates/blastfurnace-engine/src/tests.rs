// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

use super::*;
use blastfurnace_proto::*;

struct User {
    id: String,
    key: DeviceKey,
}

impl User {
    fn new(store: &Store, handle: &str) -> Self {
        let key = DeviceKey::generate();
        let id = format!("a_{handle}");
        store
            .upsert_account(&AccountInfo {
                id: id.clone(),
                handle: handle.into(),
                name: handle.to_uppercase(),
                agent: false,
            })
            .unwrap();
        let pk = key.public();
        store
            .upsert_device(&DeviceInfo {
                id: pk.id(),
                account: id.clone(),
                public: pk.to_b64(),
                name: "test".into(),
                revoked: false,
            })
            .unwrap();
        Self { id, key }
    }

    fn ev(&self, space: &str, op: Op) -> Signed {
        Event::new(space, &self.id, &self.key.public().id(), op).sign(&self.key)
    }
}

fn post(id: &str, title: &str) -> Op {
    Op::PostCreate {
        post: id.into(),
        title: title.into(),
        body: String::new(),
        post_type: PostType::Discussion,
        no_bump: false,
        card: None,
    }
}

fn comment(id: &str, post: &str, parent: Option<&str>, body: &str) -> Op {
    Op::CommentCreate {
        comment: id.into(),
        post: post.into(),
        parent: parent.map(str::to_string),
        body: body.into(),
        comment_kind: CommentKind::Comment,
        anchor: None,
        card: None,
    }
}

fn space(s: &mut Store, owner: &User, id: &str) {
    s.host_apply(&owner.ev(
        id,
        Op::SpaceCreate {
            name: id.into(),
            topic: String::new(),
            space_kind: SpaceKind::Closed,
            project: true,
        },
    ))
    .unwrap();
}

fn add(s: &mut Store, by: &User, space: &str, who: &User) {
    s.host_apply(&by.ev(
        space,
        Op::MemberSet {
            account: who.id.clone(),
            role: Role::Member,
        },
    ))
    .unwrap();
}

#[test]
fn tree_paths_bumps_and_lanes() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_osaka");
    add(&mut s, &aiko, "s_osaka", &ken);

    s.host_apply(&aiko.ev("s_osaka", post("p_build", "Build fails on Xcode")))
        .unwrap();
    s.host_apply(&aiko.ev("s_osaka", post("p_other", "Lunch")))
        .unwrap();
    s.host_apply(&ken.ev("s_osaka", comment("c_1", "p_build", None, "Same on CI")))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_osaka",
        comment("c_2", "p_build", Some("c_1"), "Which cache?"),
    ))
    .unwrap();
    s.host_apply(&ken.ev(
        "s_osaka",
        comment("c_3", "p_build", Some("c_2"), "@aiko the SPM one"),
    ))
    .unwrap();
    for (i, parent) in ["c_3", "c_4", "c_5"].iter().enumerate() {
        s.host_apply(&ken.ev(
            "s_osaka",
            comment(&format!("c_{}", i + 4), "p_build", Some(parent), "deeper"),
        ))
        .unwrap();
    }

    // Feed: the bumped post comes first, with the reason.
    let feed = s.feed(&aiko.id, &FeedQuery::default()).unwrap();
    assert_eq!(feed[0].id, "p_build");
    let bump = feed[0].bump.as_ref().unwrap();
    assert_eq!(bump.who.handle, "ken");
    assert_eq!(feed[0].latest.len(), 2);

    // Tree: four levels shown, deeper ones folded into a count.
    let t = s.tree(&aiko.id, "p_build", None, None).unwrap();
    assert_eq!(
        t.comments.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["c_1", "c_2", "c_3", "c_4"]
    );
    assert_eq!(t.comments[3].hidden_replies, 2);
    assert_eq!(t.comments[2].path, "000001.000001.000001");
    // Focus on a deep branch with a breadcrumb.
    let f = s.tree(&aiko.id, "p_build", Some("c_4"), None).unwrap();
    assert_eq!(f.comments[0].id, "c_4");
    assert_eq!(f.comments[0].depth, 0);
    assert_eq!(f.breadcrumb.len(), 3);

    // Lanes: Aiko was mentioned and replied to.
    let lanes = s.lanes(&aiko.id).unwrap();
    assert_eq!(lanes.needs_you.len(), 1);
    assert!(lanes.needs_you[0]
        .reasons
        .iter()
        .any(|r| r.contains("mentioned")));
    s.mark_read(&aiko.id, "p_build").unwrap();
    assert!(s.lanes(&aiko.id).unwrap().needs_you.is_empty());

    // Ken isn't in a space he wasn't added to.
    let lena = User::new(&s, "lena");
    assert!(s
        .feed(
            &lena.id,
            &FeedQuery {
                space: Some("s_osaka".into()),
                ..Default::default()
            }
        )
        .is_err());
    assert!(s
        .host_apply(&lena.ev("s_osaka", comment("c_x", "p_build", None, "hi")))
        .is_err());
}

#[test]
fn branch_copy_and_move() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_a");
    space(&mut s, &aiko, "s_b");
    add(&mut s, &aiko, "s_a", &ken);
    add(&mut s, &aiko, "s_b", &ken);
    s.host_apply(&aiko.ev("s_a", post("p_1", "Release")))
        .unwrap();
    s.host_apply(&ken.ev("s_a", comment("c_1", "p_1", None, "pricing question")))
        .unwrap();
    s.host_apply(&aiko.ev("s_a", comment("c_2", "p_1", Some("c_1"), "answer")))
        .unwrap();
    s.host_apply(&ken.ev("s_a", comment("c_3", "p_1", Some("c_2"), "follow-up")))
        .unwrap();

    s.host_apply(&ken.ev(
        "s_b",
        Op::Branch {
            new_post: "p_2".into(),
            from_post: "p_1".into(),
            from_comment: "c_1".into(),
            title: "Pricing".into(),
            mode: BranchMode::Move,
        },
    ))
    .unwrap();
    let new = s.tree(&ken.id, "p_2", None, None).unwrap();
    assert_eq!(new.body, "pricing question");
    assert_eq!(new.comments.len(), 2);
    assert_eq!(new.comments[0].depth, 0);
    assert_eq!(new.comments[0].path, "000001");
    assert_eq!(new.branched_from_title.as_deref(), Some("Release"));
    let old = s.tree(&ken.id, "p_1", None, None).unwrap();
    assert_eq!(old.comments.len(), 3);
    assert_eq!(old.comments[0].moved_to.as_deref(), Some("p_2"));
    // Can't reply under a moved branch; can reply in the new post.
    assert!(s
        .host_apply(&aiko.ev("s_a", comment("c_9", "p_1", Some("c_2"), "late")))
        .is_err());
    let top = new.comments[0].id.clone();
    s.host_apply(&aiko.ev("s_b", comment("c_10", "p_2", Some(&top), "here")))
        .unwrap();
    // Search finds it only in the new place.
    let hits = s.search(&aiko.id, "follow-up", None, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].post, "p_2");
}

#[test]
fn replica_matches_host_and_deletes_redact() {
    let mut host = Store::memory().unwrap();
    let aiko = User::new(&host, "aiko");
    let ken = User::new(&host, "ken");
    space(&mut host, &aiko, "s_a");
    add(&mut host, &aiko, "s_a", &ken);
    host.host_apply(&aiko.ev("s_a", post("p_1", "日本語のタイトル")))
        .unwrap();
    host.host_apply(&ken.ev("s_a", comment("c_1", "p_1", None, "secret words")))
        .unwrap();
    host.host_apply(&ken.ev("s_a", comment("c_2", "p_1", Some("c_1"), "reply")))
        .unwrap();
    host.host_apply(&ken.ev(
        "s_a",
        Op::Delete {
            target: "c_1".into(),
        },
    ))
    .unwrap();
    // Aiko can't delete Ken's comment... but she owns the space, so she can.
    host.host_apply(&aiko.ev(
        "s_a",
        Op::React {
            target: "c_2".into(),
            emoji: "👍".into(),
            on: true,
        },
    ))
    .unwrap();
    // A forged event fails.
    let mut forged = ken.ev("s_a", comment("c_3", "p_1", None, "x"));
    forged.event.author = aiko.id.clone();
    assert!(host.host_apply(&forged).is_err());
    // A duplicate says so.
    let dup = aiko.ev(
        "s_a",
        Op::React {
            target: "c_2".into(),
            emoji: "🎉".into(),
            on: true,
        },
    );
    host.host_apply(&dup).unwrap();
    assert!(host
        .host_apply(&dup)
        .unwrap_err()
        .to_string()
        .starts_with("duplicate:"));

    let log = host.events_for(&ken.id, 0, 1000).unwrap();
    assert!(log.iter().any(|e| e.redacted));
    assert!(!serde_json::to_string(&log)
        .unwrap()
        .contains("secret words"));

    let mut replica = Store::memory().unwrap();
    for a in host.accounts().unwrap() {
        replica.upsert_account(&a).unwrap();
        for d in host.devices_of(&a.id).unwrap() {
            replica.upsert_device(&d).unwrap();
        }
    }
    for e in &log {
        replica.replica_apply(e.seq, &e.event, e.redacted).unwrap();
    }
    let a = host.tree(&ken.id, "p_1", None, None).unwrap();
    let b = replica.tree(&ken.id, "p_1", None, None).unwrap();
    assert_eq!(
        serde_json::to_value(&a.comments).unwrap(),
        serde_json::to_value(&b.comments).unwrap()
    );
    assert!(b.comments[0].deleted);
    assert_eq!(b.comments[1].reactions.len(), 2);
    // Japanese search via trigrams.
    assert_eq!(
        replica.search(&ken.id, "タイトル", None, 5).unwrap().len(),
        1
    );
    assert_eq!(replica.search(&ken.id, "日本", None, 5).unwrap().len(), 1);
}

#[test]
fn tasks_runs_and_permissions() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let bot = User::new(&s, "claude");
    space(&mut s, &aiko, "s_a");
    add(&mut s, &aiko, "s_a", &ken);
    s.host_apply(&aiko.ev(
        "s_a",
        Op::MemberSet {
            account: bot.id.clone(),
            role: Role::Agent,
        },
    ))
    .unwrap();
    s.host_apply(&aiko.ev("s_a", post("p_1", "Ship it")))
        .unwrap();
    s.host_apply(&ken.ev("s_a", comment("c_1", "p_1", None, "@claude find why")))
        .unwrap();
    // Ken can't promote himself.
    assert!(s
        .host_apply(&ken.ev(
            "s_a",
            Op::MemberSet {
                account: ken.id.clone(),
                role: Role::Admin
            }
        ))
        .is_err());
    // Nor edit Aiko's post.
    assert!(s
        .host_apply(&ken.ev(
            "s_a",
            Op::PostEdit {
                post: "p_1".into(),
                title: Some("x".into()),
                body: None,
                card: None,
            }
        ))
        .is_err());

    s.host_apply(&aiko.ev(
        "s_a",
        Op::TaskSet {
            task: "t_1".into(),
            post: "p_1".into(),
            comment: Some("c_1".into()),
            title: "Fix cache".into(),
            owner: Some(ken.id.clone()),
            due: Some(now_ms() + 86_400_000),
            status: TaskStatus::Todo,
            priority: 2,
            labels: vec!["ci".into()],
        },
    ))
    .unwrap();
    let lanes = s.lanes(&ken.id).unwrap();
    assert_eq!(lanes.my_tasks.len(), 1);
    assert!(lanes
        .needs_you
        .iter()
        .any(|i| i.reasons.iter().any(|r| r.contains("task"))));

    let run = |state: RunState| Op::RunSet {
        run: "r_1".into(),
        post: "p_1".into(),
        request_comment: Some("c_1".into()),
        agent: bot.id.clone(),
        state,
        steps: vec![RunStep {
            text: "Read build log".into(),
            state: RunState::Done,
        }],
        summary: Some("Linker picks the old lib".into()),
        result_comment: None,
        node: None,
    };
    s.host_apply(&ken.ev("s_a", run(RunState::Queued))).unwrap();
    s.host_apply(&bot.ev("s_a", run(RunState::Running)))
        .unwrap();
    // Mai is neither the agent, nor who asked, nor a reviewer.
    let mai = User::new(&s, "mai");
    add(&mut s, &aiko, "s_a", &mai);
    assert!(s
        .host_apply(&mai.ev("s_a", run(RunState::Stopped)))
        .is_err());
    s.mark_read(&ken.id, "p_1").unwrap();
    s.host_apply(&bot.ev("s_a", run(RunState::Done))).unwrap();
    let lanes = s.lanes(&ken.id).unwrap();
    assert_eq!(lanes.agent_reports.len(), 1);
    let t = s.tree(&ken.id, "p_1", None, None).unwrap();
    assert_eq!(t.runs[0].state, "done");
    assert_eq!(t.comments[0].kind, "task");
}

#[test]
fn wrong_key_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let s = Store::open(&path, &[1u8; 32]).unwrap();
        s.meta_set("x", "y").unwrap();
    }
    let e = Store::open(&path, &[2u8; 32]).err().unwrap();
    assert!(e.to_string().starts_with("locked:"));
    // And the file holds no plaintext.
    let raw = std::fs::read(&path).unwrap();
    assert!(!raw.windows(6).any(|w| w == b"SQLite"));
    assert_eq!(
        Store::open(&path, &[1u8; 32])
            .unwrap()
            .meta_get("x")
            .unwrap()
            .as_deref(),
        Some("y")
    );
}

#[test]
fn heat_ideas_and_activity() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let mai = User::new(&s, "mai");
    space(&mut s, &aiko, "s_x");
    add(&mut s, &aiko, "s_x", &ken);
    add(&mut s, &aiko, "s_x", &mai);
    let idea = Op::PostCreate {
        post: "p_idea".into(),
        title: "Dark mode for the board".into(),
        body: String::new(),
        post_type: PostType::Idea,
        no_bump: false,
        card: None,
    };
    s.host_apply(&aiko.ev("s_x", idea)).unwrap();
    s.host_apply(&aiko.ev("s_x", post("p_quiet", "Quiet post")))
        .unwrap();
    let now = now_ms();

    // A new idea is a spark; a quiet post has no heat.
    assert_eq!(s.heat("p_idea", now).unwrap().label, "Spark");
    assert_eq!(s.heat("p_quiet", now).unwrap().level, "none");

    // People pile in: it becomes a flame, then a wildfire.
    s.host_apply(&ken.ev("s_x", comment("c_1", "p_idea", None, "Yes please")))
        .unwrap();
    s.host_apply(&mai.ev("s_x", comment("c_2", "p_idea", None, "Me too")))
        .unwrap();
    assert_eq!(s.heat("p_idea", now).unwrap().label, "Flame");
    for i in 3..6 {
        let who = if i % 2 == 0 { &ken } else { &mai };
        s.host_apply(&who.ev("s_x", comment(&format!("c_{i}"), "p_idea", None, "+1")))
            .unwrap();
    }
    let h = s.heat("p_idea", now).unwrap();
    assert_eq!(h.label, "Wildfire", "{h:?}");

    // An ordinary post with the same talk is On fire!
    for i in 10..16 {
        let who = if i % 2 == 0 { &ken } else { &mai };
        s.host_apply(&who.ev("s_x", comment(&format!("c_{i}"), "p_quiet", None, "hm")))
            .unwrap();
    }
    assert_eq!(s.heat("p_quiet", now).unwrap().label, "On fire!");

    // Day-old talk cools down.
    assert_eq!(
        s.heat("p_quiet", now + 2 * 24 * 3600 * 1000).unwrap().level,
        "none"
    );

    let a = s.activity(&aiko.id, now_ms()).unwrap();
    assert_eq!(a.pulse.len(), 30);
    assert!(a.pulse.iter().sum::<i64>() >= 12);
    assert_eq!(a.messages_last_hour, 13);
    let active: Vec<_> = a
        .active_people
        .iter()
        .map(|p| p.person.handle.as_str())
        .collect();
    assert!(
        active.contains(&"ken") && active.contains(&"mai") && !active.contains(&"aiko"),
        "{active:?}"
    );
    let hot: Vec<_> = a.hot.iter().map(|h| h.heat.label).collect();
    assert_eq!(hot.len(), 2);
    assert!(
        hot.contains(&"Wildfire") && hot.contains(&"On fire!"),
        "{hot:?}"
    );
    assert!(
        a.happenings[0].text.starts_with("replied in “Quiet post”"),
        "{:?}",
        a.happenings[0]
    );

    let m = s.heat_map(&aiko.id, now_ms(), "day").unwrap();
    assert_eq!(m.spaces.len(), 1);
    assert_eq!(m.spaces[0].cells.len(), 24);
    assert_eq!(
        m.spaces[0].cells[23], m.spaces[0].total,
        "everything happened in the last hour"
    );
    assert!(m.people.iter().any(|p| p.name == "KEN"));
    assert!(!m.spaces[0].hot.is_empty());
    assert_eq!(
        s.heat_map(&aiko.id, now_ms(), "month").unwrap().spaces[0]
            .cells
            .len(),
        30
    );

    // Someone outside the space sees none of it.
    let out = User::new(&s, "out");
    let a = s.activity(&out.id, now_ms()).unwrap();
    assert!(a.happenings.is_empty() && a.hot.is_empty() && a.pulse.iter().all(|n| *n == 0));
    assert!(s
        .heat_map(&out.id, now_ms(), "day")
        .unwrap()
        .spaces
        .is_empty());
}

#[test]
fn reviewers_check_work() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let rin = User::new(&s, "rin");
    let bot = User::new(&s, "bot");
    space(&mut s, &aiko, "s_x");
    add(&mut s, &aiko, "s_x", &ken);
    s.host_apply(&aiko.ev(
        "s_x",
        Op::MemberSet {
            account: rin.id.clone(),
            role: Role::Reviewer,
        },
    ))
    .unwrap();
    s.host_apply(&aiko.ev(
        "s_x",
        Op::MemberSet {
            account: bot.id.clone(),
            role: Role::Agent,
        },
    ))
    .unwrap();
    s.host_apply(&ken.ev("s_x", post("p_1", "Ship it?")))
        .unwrap();
    let run = |by: &User, state: RunState| {
        by.ev(
            "s_x",
            Op::RunSet {
                run: "r_1".into(),
                post: "p_1".into(),
                request_comment: None,
                agent: bot.id.clone(),
                state,
                steps: vec![],
                summary: None,
                result_comment: None,
                node: None,
            },
        )
    };
    s.host_apply(&ken.ev(
        "s_x",
        Op::RunSet {
            run: "r_1".into(),
            post: "p_1".into(),
            request_comment: None,
            agent: bot.id.clone(),
            state: RunState::NeedsApproval,
            steps: vec![],
            summary: None,
            result_comment: None,
            node: None,
        },
    ))
    .unwrap();
    let state = |by: &User| {
        by.ev(
            "s_x",
            Op::PostSetState {
                post: "p_1".into(),
                state: PostState::Resolved,
                answer: None,
            },
        )
    };

    // A plain member can't sign off on someone else's post or run...
    let other = User::new(&s, "mai");
    add(&mut s, &aiko, "s_x", &other);
    assert!(s.host_apply(&state(&other)).is_err());
    assert!(s.host_apply(&run(&other, RunState::Running)).is_err());
    // ...a reviewer can.
    s.host_apply(&run(&rin, RunState::Running)).unwrap();
    s.host_apply(&state(&rin)).unwrap();
    // A reviewer still can't manage the space.
    assert!(s
        .host_apply(&rin.ev(
            "s_x",
            Op::MemberSet {
                account: other.id.clone(),
                role: Role::Admin
            }
        ))
        .is_err());
}

#[test]
fn nodes_take_and_hand_off_runs() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let bot = User::new(&s, "bot");
    let mai = User::new(&s, "mai");
    space(&mut s, &aiko, "s_n");
    add(&mut s, &aiko, "s_n", &ken);
    add(&mut s, &aiko, "s_n", &mai);
    s.host_apply(&aiko.ev(
        "s_n",
        Op::MemberSet {
            account: bot.id.clone(),
            role: Role::Agent,
        },
    ))
    .unwrap();
    s.host_apply(&ken.ev("s_n", post("p_1", "Flaky test")))
        .unwrap();
    let mai_mac = mai.key.public().id();
    let ken_mac = ken.key.public().id();
    let run = |by: &User, state: RunState, node: Option<&str>| {
        by.ev(
            "s_n",
            Op::RunSet {
                run: "r_1".into(),
                post: "p_1".into(),
                request_comment: None,
                agent: bot.id.clone(),
                state,
                steps: vec![],
                summary: None,
                result_comment: None,
                node: node.map(Into::into),
            },
        )
    };
    let offer = |by: &User, accepting: bool| {
        by.ev(
            "s_n",
            Op::NodeSet {
                name: "Mac".into(),
                runners: vec!["claude-code".into()],
                accepting,
            },
        )
    };

    // A run can't be placed on a machine that isn't offering.
    assert!(s
        .host_apply(&run(&ken, RunState::Queued, Some(&mai_mac)))
        .is_err());
    s.host_apply(&offer(&mai, true)).unwrap();
    s.host_apply(&run(&ken, RunState::Queued, Some(&mai_mac)))
        .unwrap();
    assert_eq!(s.runs_on_node(&mai_mac).unwrap().len(), 1);
    assert_eq!(s.nodes(&ken.id, None).unwrap()[0].active_runs, 1);

    // Only the node it's on reports progress: not the agent account elsewhere.
    assert!(s.host_apply(&run(&bot, RunState::Running, None)).is_err());
    s.host_apply(&run(&mai, RunState::Running, None)).unwrap();

    // The node hands it to Ken's machine once that offers too.
    assert!(s
        .host_apply(&run(&mai, RunState::Queued, Some(&ken_mac)))
        .is_err());
    s.host_apply(&offer(&ken, true)).unwrap();
    s.host_apply(&run(&mai, RunState::Queued, Some(&ken_mac)))
        .unwrap();
    assert!(s.runs_on_node(&mai_mac).unwrap().is_empty());
    assert!(s.host_apply(&run(&mai, RunState::Running, None)).is_err());
    s.host_apply(&run(&ken, RunState::Done, None)).unwrap();
    assert!(s.runs_on_node(&ken_mac).unwrap().is_empty());
    assert_eq!(
        s.run("r_1").unwrap().unwrap().node.as_deref(),
        Some(ken_mac.as_str())
    );
}

#[test]
fn memory_notebooks() {
    use crate::memory::Notebook;
    let s = Store::memory().unwrap();
    let nb = Notebook::Encrypted(&s, crate::memory::MEMORY);
    nb.write("MEMORY.md", "# Index\n- [[people/aiko]]", "a_x")
        .unwrap();
    nb.write("people/aiko.md", "Likes short PRs", "a_x")
        .unwrap();
    assert_eq!(nb.list().unwrap().len(), 2);
    assert!(nb.digest(100).starts_with("# Index"));
    for bad in [
        "../x.md",
        "/etc/x.md",
        "a/../../x.md",
        ".obsidian/x.md",
        "x.txt",
        "",
    ] {
        assert!(nb.write(bad, "no", "a_x").is_err(), "{bad}");
    }
    nb.delete("people/aiko.md").unwrap();
    assert!(nb.read("people/aiko.md").is_err());

    let dir = std::env::temp_dir().join(format!(
        "blastfurnace-mem-{}",
        blastfurnace_proto::new_id("t")
    ));
    std::fs::create_dir_all(dir.join(".obsidian")).unwrap();
    let f = Notebook::Folder(dir.clone());
    f.write("Ideas/Spark.md", "anvil", "a_x").unwrap();
    std::fs::write(dir.join(".obsidian/hidden.md"), "x").unwrap();
    assert_eq!(
        f.list()
            .unwrap()
            .iter()
            .map(|n| n.path.as_str())
            .collect::<Vec<_>>(),
        vec!["Ideas/Spark.md"]
    );
    // A symlink can't lead a note out of the vault.
    #[cfg(unix)]
    {
        let outside = std::env::temp_dir().join(format!(
            "blastfurnace-out-{}",
            blastfurnace_proto::new_id("t")
        ));
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        assert!(f.write("link/x.md", "no", "a_x").is_err());
        let _ = std::fs::remove_dir_all(outside);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lists_merge_cells_and_pin() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let rin = User::new(&s, "rin");
    space(&mut s, &aiko, "s_l");
    add(&mut s, &aiko, "s_l", &ken);
    s.host_apply(&aiko.ev("s_l", post("p_1", "Plan"))).unwrap();
    let cols = vec![
        ListColumn {
            id: "title".into(),
            name: "Title".into(),
            ty: ColumnType::Text,
            options: vec![],
        },
        ListColumn {
            id: "status".into(),
            name: "Status".into(),
            ty: ColumnType::Status,
            options: vec!["To do".into(), "Done".into()],
        },
    ];
    let set = |pinned: Vec<String>| Op::ListSet {
        list: "l_1".into(),
        name: "Tracker".into(),
        columns: cols.clone(),
        view: "board".into(),
        group_by: Some("status".into()),
        pinned,
        archived: false,
    };
    s.host_apply(&aiko.ev("s_l", set(vec!["p_1".into()])))
        .unwrap();
    let cell =
        |k: &str, v: &str| std::collections::BTreeMap::from([(k.to_string(), v.to_string())]);
    s.host_apply(&ken.ev(
        "s_l",
        Op::ListItemSet {
            item: "li_1".into(),
            list: "l_1".into(),
            values: cell("title", "Ship it"),
            position: None,
            removed: false,
        },
    ))
    .unwrap();
    // Another person changes another cell: both survive.
    s.host_apply(&aiko.ev(
        "s_l",
        Op::ListItemSet {
            item: "li_1".into(),
            list: "l_1".into(),
            values: cell("status", "Done"),
            position: None,
            removed: false,
        },
    ))
    .unwrap();
    let d = s.list("a_ken", "l_1").unwrap();
    assert_eq!(
        d.items[0].values.get("title").map(String::as_str),
        Some("Ship it")
    );
    assert_eq!(
        d.items[0].values.get("status").map(String::as_str),
        Some("Done")
    );
    assert_eq!(s.lists("a_ken", None, Some("p_1"), false).unwrap().len(), 1);
    // Outsiders can neither see nor change it.
    assert!(s.list("a_rin", "l_1").is_err());
    assert!(s
        .host_apply(&rin.ev(
            "s_l",
            Op::ListItemSet {
                item: "li_2".into(),
                list: "l_1".into(),
                values: cell("title", "x"),
                position: None,
                removed: false
            }
        ))
        .is_err());
    // A column that doesn't exist can't be grouped by.
    let mut bad = set(vec![]);
    if let Op::ListSet { group_by, .. } = &mut bad {
        *group_by = Some("nope".into());
    }
    assert!(s.host_apply(&aiko.ev("s_l", bad)).is_err());
}

#[test]
fn thread_events_cover_the_thread() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    space(&mut s, &aiko, "s_t");
    s.host_apply(&aiko.ev("s_t", post("p_1", "One"))).unwrap();
    s.host_apply(&aiko.ev("s_t", post("p_2", "Other"))).unwrap();
    s.host_apply(&aiko.ev("s_t", comment("c_1", "p_1", None, "hi")))
        .unwrap();
    s.host_apply(&aiko.ev("s_t", comment("c_2", "p_1", Some("c_1"), "reply")))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_t",
        Op::React {
            target: "c_2".into(),
            emoji: "👍".into(),
            on: true,
        },
    ))
    .unwrap();
    s.host_apply(&aiko.ev("s_t", comment("c_3", "p_2", None, "elsewhere")))
        .unwrap();
    let all = s.thread_events("p_1", s.last_seq().unwrap()).unwrap();
    assert_eq!(all.len(), 4);
    let early = s.thread_events("p_1", 3).unwrap();
    assert_eq!(early.len(), 1);
}
