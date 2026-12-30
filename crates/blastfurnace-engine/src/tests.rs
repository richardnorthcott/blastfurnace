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
                avatar: None,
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
            e2ee: false,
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

    // Out of the space takes someone who manages posts there.
    let away = Op::Branch {
        new_post: "p_2".into(),
        from_post: "p_1".into(),
        from_comment: "c_1".into(),
        title: "Pricing".into(),
        mode: BranchMode::Move,
    };
    assert!(s.host_apply(&ken.ev("s_b", away.clone())).is_err());
    s.host_apply(&aiko.ev("s_b", away)).unwrap();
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
        replica.replica_apply(e).unwrap();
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
            start: None,
            milestone: None,
            depends_on: None,
            clear: vec![],
            work: Default::default(),
            estimate_minutes: None,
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
                isolation: vec![],
                terminals: None,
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

fn task(id: &str, title: &str, due: Option<i64>, deps: Option<Vec<&str>>) -> Op {
    task_on("p_1", id, title, due, deps)
}

fn task_on(post: &str, id: &str, title: &str, due: Option<i64>, deps: Option<Vec<&str>>) -> Op {
    Op::TaskSet {
        task: id.into(),
        post: post.into(),
        comment: None,
        title: title.into(),
        owner: None,
        due,
        status: TaskStatus::Todo,
        priority: 0,
        labels: vec![],
        start: None,
        milestone: None,
        depends_on: deps.map(|d| {
            d.into_iter()
                .map(|t| TaskDep {
                    task: t.into(),
                    lag_days: 0,
                })
                .collect()
        }),
        estimate_minutes: None,
        clear: vec![],
        work: Default::default(),
    }
}

/// A task op with a start, milestone flag or fields to clear.
fn planned(mut op: Op, at: Option<i64>, ms: Option<bool>, clr: &[&str]) -> Op {
    if let Op::TaskSet {
        start,
        milestone,
        clear,
        ..
    } = &mut op
    {
        *start = at;
        *milestone = ms;
        *clear = clr.iter().map(|c| c.to_string()).collect();
    }
    op
}

#[test]
fn task_dependencies_refuse_loops() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    space(&mut s, &aiko, "s_a");
    space(&mut s, &aiko, "s_b");
    s.host_apply(&aiko.ev("s_a", post("p_1", "Launch")))
        .unwrap();
    s.host_apply(&aiko.ev("s_b", post("p_2", "Elsewhere")))
        .unwrap();
    for (id, deps) in [
        ("t_a", None),
        ("t_b", Some(vec!["t_a"])),
        ("t_c", Some(vec!["t_b"])),
    ] {
        s.host_apply(&aiko.ev("s_a", task(id, id, None, deps)))
            .unwrap();
    }
    // a waits for c, which waits for b, which waits for a: a loop.
    let e = s
        .host_apply(&aiko.ev("s_a", task("t_a", "t_a", None, Some(vec!["t_c"]))))
        .unwrap_err();
    assert!(e.to_string().contains("loop"), "{e}");
    // Nor can a task wait for itself, or a task that doesn't exist.
    assert!(s
        .host_apply(&aiko.ev("s_a", task("t_a", "t_a", None, Some(vec!["t_a"]))))
        .is_err());
    assert!(s
        .host_apply(&aiko.ev("s_a", task("t_a", "t_a", None, Some(vec!["t_nope"]))))
        .is_err());
    // Nor wait for a task in another space.
    s.host_apply(&aiko.ev("s_b", task_on("p_2", "t_x", "Other", None, None)))
        .unwrap();
    let e = s
        .host_apply(&aiko.ev("s_a", task("t_a", "t_a", None, Some(vec!["t_x"]))))
        .unwrap_err();
    assert!(e.to_string().contains("same space"), "{e}");
    // A detour that doesn't loop is fine: c also waits for a.
    s.host_apply(&aiko.ev("s_a", task("t_c", "t_c", None, Some(vec!["t_b", "t_a"]))))
        .unwrap();
    assert_eq!(s.task_plan("t_c").unwrap().depends_on.len(), 2);
    // Re-saving a task without the field keeps its dependencies.
    s.host_apply(&aiko.ev("s_a", task("t_c", "renamed", None, None)))
        .unwrap();
    assert_eq!(s.task_plan("t_c").unwrap().depends_on.len(), 2);
    // [] clears them.
    s.host_apply(&aiko.ev("s_a", task("t_c", "t_c", None, Some(vec![]))))
        .unwrap();
    assert!(s.task_plan("t_c").unwrap().depends_on.is_empty());
}

#[test]
fn old_task_events_still_verify_and_keep_plans() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    space(&mut s, &aiko, "s_a");
    s.host_apply(&aiko.ev("s_a", post("p_1", "Launch")))
        .unwrap();
    s.host_apply(&aiko.ev("s_a", task("t_a", "Design", None, None)))
        .unwrap();
    let day = 86_400_000;
    let due = now_ms() + 10 * day;
    s.host_apply(&aiko.ev(
        "s_a",
        planned(
            task("t_b", "Build", Some(due), Some(vec!["t_a"])),
            Some(due - 3 * day),
            None,
            &[],
        ),
    ))
    .unwrap();

    // A task_set signed by an app from before tasks.dependencies: exactly
    // the bytes it signed, with none of the new fields.
    let ev = serde_json::json!({
        "v": 1, "space": "s_a", "author": aiko.id, "device": aiko.key.public().id(),
        "ts": now_ms(),
        "op": {"kind": "task_set", "task": "t_b", "post": "p_1", "title": "Build it",
               "due": due, "status": "doing", "priority": 1, "labels": ["web"]}
    });
    let bytes = canonical::to_vec(&ev);
    let parsed: Event = serde_json::from_value(ev.clone()).unwrap();
    assert_eq!(
        parsed.canonical_bytes(),
        bytes,
        "re-serialising changed the bytes"
    );
    let signed = Signed {
        id: parsed.id(),
        event: parsed,
        sig: b64(&aiko.key.sign(EVENT_CTX, &bytes)),
    };
    let wire: Signed = serde_json::from_str(&serde_json::to_string(&signed).unwrap()).unwrap();
    s.host_apply(&wire).unwrap();
    // The old app changed what it knows about and left the plan alone.
    let plan = s.task_plan("t_b").unwrap();
    assert_eq!(plan.start, Some(due - 3 * day));
    assert_eq!(plan.depends_on[0].task, "t_a");
    let rows = s
        .tasks(&aiko.id, &TaskQuery::default(), Some("p_1"))
        .unwrap();
    let b = rows.iter().find(|t| t.id == "t_b").unwrap();
    assert_eq!(b.title, "Build it");
    assert_eq!(b.status, "doing");
    assert_eq!(b.start, Some(due - 3 * day));

    // Starting after the due date is refused; clearing start works.
    assert!(s
        .host_apply(&aiko.ev(
            "s_a",
            planned(
                task("t_b", "Build", Some(due), None),
                Some(due + day),
                None,
                &[]
            ),
        ))
        .is_err());
    s.host_apply(&aiko.ev(
        "s_a",
        planned(
            task("t_b", "Build", Some(due), None),
            None,
            None,
            &["start"],
        ),
    ))
    .unwrap();
    assert_eq!(s.task_plan("t_b").unwrap().start, None);
}

#[test]
fn goals_gantt_and_rollup() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let ext = User::new(&s, "ext");
    space(&mut s, &aiko, "s_a");
    add(&mut s, &aiko, "s_a", &ken);
    s.host_apply(&aiko.ev("s_a", post("p_1", "Launch")))
        .unwrap();
    let day = 86_400_000;
    let now = now_ms();
    s.host_apply(&aiko.ev("s_a", task("t_a", "Design", Some(now - day), None)))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_a",
        task("t_b", "Build", Some(now + 3 * day), Some(vec!["t_a"])),
    ))
    .unwrap();
    s.host_apply(&aiko.ev(
        "s_a",
        planned(
            task("t_m", "Beta", Some(now + 5 * day), Some(vec!["t_b"])),
            Some(now),
            Some(true),
            &[],
        ),
    ))
    .unwrap();
    // A milestone has no start.
    assert_eq!(s.task_plan("t_m").unwrap().start, None);
    assert!(s.task_plan("t_m").unwrap().milestone);

    let goal = |progress: Option<u8>, status: GoalStatus| Op::GoalSet {
        goal: "g_1".into(),
        title: "Ship the beta".into(),
        description: "Before the conference".into(),
        target: Some(now + 5 * day),
        owner: Some(ken.id.clone()),
        status,
        progress,
        archived: false,
    };
    s.host_apply(&aiko.ev("s_a", goal(None, GoalStatus::OnTrack)))
        .unwrap();
    // Only members can own goals, and only writers set them.
    assert!(s
        .host_apply(&ext.ev("s_a", goal(None, GoalStatus::OnTrack)))
        .is_err());
    let link = |target: &str, on: bool| Op::GoalLink {
        goal: "g_1".into(),
        target: target.into(),
        on,
    };
    s.host_apply(&aiko.ev("s_a", link("t_a", true))).unwrap();
    s.host_apply(&aiko.ev("s_a", link("t_b", true))).unwrap();
    assert!(s.host_apply(&aiko.ev("s_a", link("t_nope", true))).is_err());
    let g = &s.goals(&ken.id, Some("s_a"), None, false).unwrap()[0];
    assert_eq!((g.tasks_total, g.tasks_done, g.progress), (2, 0, 0));
    assert_eq!(g.owner.as_ref().unwrap().id, ken.id);
    assert_eq!(g.links.len(), 2);
    // Finishing one moves it to half.
    let mut done = task("t_a", "Design", Some(now - day), None);
    if let Op::TaskSet { status, .. } = &mut done {
        *status = TaskStatus::Done;
    }
    s.host_apply(&aiko.ev("s_a", done)).unwrap();
    assert_eq!(
        s.goals(&ken.id, None, Some("g_1"), false).unwrap()[0].progress,
        50
    );
    // Linking the post brings all its tasks (t_m too).
    s.host_apply(&aiko.ev("s_a", link("p_1", true))).unwrap();
    assert_eq!(
        s.goals(&ken.id, None, Some("g_1"), false).unwrap()[0].tasks_total,
        3
    );
    // Progress set by hand wins.
    s.host_apply(&aiko.ev("s_a", goal(Some(80), GoalStatus::AtRisk)))
        .unwrap();
    let g = &s.goals(&ken.id, None, Some("g_1"), false).unwrap()[0];
    assert_eq!(
        (g.progress, g.progress_set, g.status.as_str()),
        (80, true, "at_risk")
    );
    // Outsiders see nothing.
    assert!(s.goals(&ext.id, None, None, true).unwrap().is_empty());
    assert!(s
        .task_plan("t_b")
        .unwrap()
        .goals
        .contains(&"g_1".to_string()));

    let gantt = s.gantt(&ken.id, "s_a", now).unwrap();
    assert_eq!(gantt.tasks.len(), 3);
    let m = gantt.tasks.iter().find(|t| t.id == "t_m").unwrap();
    assert!(m.milestone && m.waiting);
    assert_eq!(m.depends_on[0].task, "t_b");
    assert!(!gantt.tasks.iter().find(|t| t.id == "t_b").unwrap().waiting);
    assert_eq!(gantt.goals.len(), 1);
    assert!(s.gantt(&ext.id, "s_a", now).is_err());

    let r = s.space_rollup(&ken.id, "s_a", now).unwrap().unwrap();
    assert_eq!((r.open, r.done, r.overdue), (2, 1, 0));
    assert_eq!(r.milestones[0].task, "t_m");
    assert_eq!(r.goals.at_risk, 1);
    assert_eq!(r.heat, "hot");
    assert_eq!(r.risk, "at_risk", "{:?}", r.reasons);
    assert!(s.space_rollup(&ext.id, "s_a", now).unwrap().is_none());
    // An overdue milestone puts the project off track.
    let r = s
        .space_rollup(&ken.id, "s_a", now + 6 * day)
        .unwrap()
        .unwrap();
    assert_eq!(r.risk, "off_track", "{:?}", r.reasons);
    assert_eq!(
        s.portfolio_rollup(&ext.id, &["s_a".into()], now)
            .unwrap()
            .len(),
        0
    );
}

fn card(action: &str, secret: &str) -> Card {
    Card {
        kind: "test".into(),
        title: secret.into(),
        fields: vec![CardField {
            label: "Note".into(),
            value: secret.into(),
        }],
        actions: vec![CardAction {
            id: "go".into(),
            label: "Go".into(),
            action: action.into(),
            params: serde_json::Value::Null,
        }],
    }
}

/// A replica holding the host's directory.
fn replica_of(host: &Store) -> Store {
    let replica = Store::memory().unwrap();
    for a in host.accounts().unwrap() {
        replica.upsert_account(&a).unwrap();
        for d in host.devices_of(&a.id).unwrap() {
            replica.upsert_device(&d).unwrap();
        }
    }
    replica
}

/// A host with a post and a comment, both with cards, then the post deleted.
fn deleted_thread() -> (Store, User, User) {
    let mut host = Store::memory().unwrap();
    let aiko = User::new(&host, "aiko");
    let ken = User::new(&host, "ken");
    space(&mut host, &aiko, "s_a");
    add(&mut host, &aiko, "s_a", &ken);
    host.host_apply(&aiko.ev(
        "s_a",
        Op::PostCreate {
            post: "p_1".into(),
            title: "post words".into(),
            body: "more post words".into(),
            post_type: PostType::Discussion,
            no_bump: false,
            card: Some(card("resolve", "post card words")),
        },
    ))
    .unwrap();
    host.host_apply(&ken.ev(
        "s_a",
        Op::CommentCreate {
            comment: "c_1".into(),
            post: "p_1".into(),
            parent: None,
            body: "comment words".into(),
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: Some(card("react", "comment card words")),
        },
    ))
    .unwrap();
    host.host_apply(&ken.ev(
        "s_a",
        Op::CommentEdit {
            comment: "c_1".into(),
            body: "edited comment words".into(),
        },
    ))
    .unwrap();
    host.host_apply(&aiko.ev(
        "s_a",
        Op::Delete {
            target: "p_1".into(),
        },
    ))
    .unwrap();
    (host, aiko, ken)
}

#[test]
fn redaction_erases_cards_and_names_its_delete() {
    let (host, aiko, _) = deleted_thread();
    let log = host.events_for(&aiko.id, 0, 1000).unwrap();
    let text = serde_json::to_string(&log).unwrap();
    for words in [
        "post words",
        "post card words",
        "comment words",
        "comment card words",
    ] {
        assert!(!text.contains(words), "{words} is still in the log");
    }
    let redacted: Vec<&LogEntry> = log.iter().filter(|e| e.redacted).collect();
    assert_eq!(
        redacted.len(),
        3,
        "post_create, comment_create, comment_edit"
    );
    let delete = log.last().unwrap();
    assert_eq!(delete.event.event.op.name(), "delete");
    for e in &redacted {
        let d = e
            .redaction
            .as_ref()
            .expect("a redacted entry carries its delete");
        assert_eq!(d.id, delete.event.id);
        assert!(serde_json::to_value(&e.event.event.op).unwrap()["card"].is_null());
    }
    // Entries that weren't redacted carry nothing extra.
    assert!(log
        .iter()
        .filter(|e| !e.redacted)
        .all(|e| e.redaction.is_none()));
}

#[test]
fn a_genuine_redaction_syncs() {
    let (host, aiko, _) = deleted_thread();
    let log = host.events_for(&aiko.id, 0, 1000).unwrap();
    let mut replica = replica_of(&host);
    for e in &log {
        replica.replica_apply(e).unwrap();
    }
    assert!(replica.unconfirmed_redactions().unwrap().is_empty());
    let t = replica.tree(&aiko.id, "p_1", None, None).unwrap();
    assert!(t.comments[0].deleted);
    // Through JSON, as a client gets it.
    let wire: Vec<LogEntry> = serde_json::from_str(&serde_json::to_string(&log).unwrap()).unwrap();
    let mut again = replica_of(&host);
    for e in &wire {
        again.replica_apply(e).unwrap();
    }
}

#[test]
fn forged_redacted_entries_are_refused() {
    let (host, aiko, ken) = deleted_thread();
    let log = host.events_for(&aiko.id, 0, 1000).unwrap();
    let first_redacted = log.iter().position(|e| e.redacted).unwrap();
    let before = &log[..first_redacted];
    let genuine = log[first_redacted].clone();
    assert_eq!(genuine.event.event.op.name(), "post_create");
    let fresh = || {
        let mut r = replica_of(&host);
        for e in before {
            r.replica_apply(e).unwrap();
        }
        r
    };
    let refused = |e: &LogEntry| {
        let mut r = fresh();
        let err = r.replica_apply(e).unwrap_err().to_string();
        assert!(!r.has_event(&e.event.id).unwrap(), "{err}");
    };

    // No signed delete: an unsigned event slipped in as "redacted".
    let mut e = genuine.clone();
    e.redaction = None;
    refused(&e);

    // A made-up event with the genuine delete attached: the delete names p_1,
    // not this post.
    let mut fake = ken.ev("s_a", post("p_9", "[deleted]"));
    if let Op::PostCreate { body, .. } = &mut fake.event.op {
        *body = "[deleted]".into();
    }
    let mut e = genuine.clone();
    e.event = fake;
    refused(&e);

    // The right post, but the host put words back in.
    let mut e = genuine.clone();
    if let Op::PostCreate { title, .. } = &mut e.event.event.op {
        *title = "words the host made up".into();
    }
    refused(&e);

    // The right post, but with a card.
    let mut e = genuine.clone();
    if let Op::PostCreate { card: c, .. } = &mut e.event.event.op {
        *c = Some(card("forge_action", "made up"));
    }
    refused(&e);

    // A kind a delete never redacts: making someone an owner.
    let mut e = genuine.clone();
    e.event = ken.ev(
        "s_a",
        Op::MemberSet {
            account: ken.id.clone(),
            role: Role::Owner,
        },
    );
    refused(&e);

    // A delete whose signature doesn't verify.
    let mut e = genuine.clone();
    let d = e.redaction.as_mut().unwrap();
    d.event.op = Op::Delete {
        target: "p_1".into(),
    };
    d.event.ts += 1;
    refused(&e);

    // A device that isn't the author's.
    let mut e = genuine.clone();
    e.event.event.device = ken.key.public().id();
    refused(&e);

    // The genuine one still goes in.
    fresh().replica_apply(&genuine).unwrap();
}

#[test]
fn a_redaction_backed_by_a_delete_nobody_could_make_is_caught() {
    let mut host = Store::memory().unwrap();
    let aiko = User::new(&host, "aiko");
    let ken = User::new(&host, "ken");
    space(&mut host, &aiko, "s_a");
    add(&mut host, &aiko, "s_a", &ken);
    host.host_apply(&aiko.ev("s_a", post("p_1", "Aiko's post")))
        .unwrap();
    let log = host.events_for(&aiko.id, 0, 1000).unwrap();
    // Ken, a plain member, signs a delete of Aiko's post; an honest host
    // refuses it, so a dishonest one logs it by hand.
    let delete = ken.ev(
        "s_a",
        Op::Delete {
            target: "p_1".into(),
        },
    );
    assert!(host.host_apply(&delete).is_err());
    let mut entries = log.clone();
    let last = entries.len() - 1;
    if let Op::PostCreate { title, body, .. } = &mut entries[last].event.event.op {
        *title = "[deleted]".into();
        *body = "[deleted]".into();
    }
    entries[last].redacted = true;
    entries[last].redaction = Some(delete.clone());
    let seq = entries[last].seq + 1;

    let mut replica = replica_of(&host);
    for e in &entries {
        replica.replica_apply(e).unwrap();
    }
    // Until the delete arrives, the redaction is unconfirmed.
    assert_eq!(
        replica.unconfirmed_redactions().unwrap(),
        vec![entries[last].event.id.clone()]
    );
    // When it does, in log order, the replica sees Ken wasn't allowed.
    let err = replica
        .replica_apply(&LogEntry {
            seq,
            event: delete,
            redacted: false,
            redaction: None,
        })
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("forbidden"), "{err}");
    assert_eq!(replica.unconfirmed_redactions().unwrap().len(), 1);
}

#[test]
fn card_buttons_are_limited_for_new_events_only() {
    let mut host = Store::memory().unwrap();
    let aiko = User::new(&host, "aiko");
    space(&mut host, &aiko, "s_a");
    let bad = aiko.ev(
        "s_a",
        Op::PostCreate {
            post: "p_1".into(),
            title: "Click me".into(),
            body: String::new(),
            post_type: PostType::Discussion,
            no_bump: false,
            card: Some(card("sign_out", "harmless")),
        },
    );
    let err = host.host_apply(&bad).unwrap_err().to_string();
    assert!(err.contains("can't run `sign_out`"), "{err}");
    for a in CARD_ACTIONS {
        let mut ok = bad.event.clone();
        if let Op::PostCreate { post, card: c, .. } = &mut ok.op {
            *post = new_id("p");
            *c = Some(card(a, "fine"));
        }
        host.host_apply(&ok.sign(&aiko.key)).unwrap();
    }
    // An event signed before the rule still verifies and applies.
    bad.verify(&aiko.key.public()).unwrap();
    let mut replica = replica_of(&host);
    for e in host.events_for(&aiko.id, 0, 1).unwrap() {
        replica.replica_apply(&e).unwrap();
    }
    replica
        .replica_apply(&LogEntry {
            seq: 100,
            event: bad,
            redacted: false,
            redaction: None,
        })
        .unwrap();
}

#[test]
fn entries_redacted_before_the_upgrade_find_their_delete() {
    let (host, aiko, _) = deleted_thread();
    // As a store from before schema 6 left them: no delete named, a card kept.
    host.conn
        .execute_batch(
            "DROP TABLE docs; DROP TABLE doc_versions; DROP TABLE task_lists; DROP TABLE task_places; DROP TABLE hill_items; DROP TABLE hill_updates; DROP TABLE gauges; DROP TABLE gauge_updates; DROP TABLE boosts; DROP INDEX events_boost_target; DROP TABLE project_versions; DROP INDEX tasks_version; ALTER TABLE tasks DROP COLUMN version; DROP TABLE anchoring_switches; DROP TABLE signoffs; DROP TABLE signoff_rounds; DROP TABLE signoff_answers; DROP TABLE signoff_policies; DROP TABLE member_keys; DROP TABLE device_trust; ALTER TABLE spaces DROP COLUMN high_security; ALTER TABLE nodes DROP COLUMN terminals; DROP TABLE sprint_schedules; DROP TABLE task_rules; DROP TABLE triage_settings; ALTER TABLE tasks DROP COLUMN triage; ALTER TABLE tasks DROP COLUMN triage_until;
             DROP TABLE task_view_follows; DROP TABLE task_views; DROP TABLE task_links; DROP INDEX tasks_number;
             ALTER TABLE tasks DROP COLUMN number; ALTER TABLE spaces DROP COLUMN task_prefix; ALTER TABLE spaces DROP COLUMN task_next;
             ALTER TABLE tasks DROP COLUMN repeat; ALTER TABLE tasks DROP COLUMN repeat_of;
             ALTER TABLE tasks DROP COLUMN occurrence;
             DROP INDEX tasks_parent; ALTER TABLE tasks DROP COLUMN parent;
             ALTER TABLE tasks DROP COLUMN kind;
             DROP INDEX tasks_status_id; ALTER TABLE tasks DROP COLUMN status_id;
             ALTER TABLE tasks DROP COLUMN fields; DROP TABLE field_defs; DROP TABLE status_defs;
             DROP INDEX tasks_sprint; ALTER TABLE tasks DROP COLUMN sprint; DROP TABLE sprints;
             ALTER TABLE accounts DROP COLUMN avatar;
             DROP TABLE time_entries; ALTER TABLE tasks DROP COLUMN estimate_minutes;
             DROP TABLE roles; DROP TABLE role_members; DROP TABLE mod_timeouts;
             DROP TABLE mod_bans; DROP TABLE mod_log; DROP TABLE emoji;
             DROP TABLE polls; DROP TABLE poll_votes;
             DROP TABLE run_checks; DROP TABLE run_check_files; ALTER TABLE runs DROP COLUMN review_point;
             DROP TABLE commissions; DROP TABLE commission_runs; ALTER TABLE runs DROP COLUMN state_seq;
             DROP TABLE kept; DROP TABLE opened; DROP TABLE kept_marks; DROP TABLE kept_words;
             DROP INDEX events_post; DROP INDEX events_comment; DROP INDEX events_attach_target;
             DROP INDEX events_attach_file; DROP INDEX events_member; DROP INDEX events_author;
             DROP TABLE run_sandboxes; DROP TABLE fts_rows; DROP TABLE agent_policies; ALTER TABLE nodes DROP COLUMN isolation;
             ALTER TABLE spaces DROP COLUMN slow_mode;
             DROP TABLE mls_roster;
             ALTER TABLE spaces DROP COLUMN e2ee;
             ALTER TABLE spaces DROP COLUMN mls_epoch;
             DROP INDEX runs_seq;
             DROP INDEX runs_requested_by;
             ALTER TABLE runs DROP COLUMN review;
             ALTER TABLE runs DROP COLUMN review_by;
             ALTER TABLE runs DROP COLUMN review_note;
             ALTER TABLE runs DROP COLUMN review_at;
             ALTER TABLE runs DROP COLUMN artifacts;
             DROP INDEX events_redacted_by;
             ALTER TABLE events DROP COLUMN redacted_by;
             UPDATE events SET json = json_set(json, '$.event.op.card', json('{\"kind\":\"x\",\"title\":\"old card words\"}'))
               WHERE redacted = 1 AND kind IN ('post_create', 'comment_create');
             UPDATE meta SET v = '5' WHERE k = 'schema';",
        )
        .unwrap();
    crate::schema::migrate(&host.conn).unwrap();
    let log = host.events_for(&aiko.id, 0, 1000).unwrap();
    assert!(!serde_json::to_string(&log)
        .unwrap()
        .contains("old card words"));
    let delete = &log.last().unwrap().event.id;
    for e in log.iter().filter(|e| e.redacted) {
        assert_eq!(&e.redaction.as_ref().unwrap().id, delete);
    }
    let mut replica = replica_of(&host);
    for e in &log {
        replica.replica_apply(e).unwrap();
    }
}

#[test]
fn a_store_from_the_old_migration_numbering_continues_from_nine() {
    let host = Store::memory().unwrap();
    let schema = |h: &Store| -> String {
        h.conn
            .query_row("SELECT v FROM meta WHERE k = 'schema'", [], |r| r.get(0))
            .unwrap()
    };
    let latest = schema(&host);
    // As a build of main with placeholders 9 to 11 left it: roles at 12,
    // and nothing after them.
    host.conn
        .execute_batch(
            "DROP TABLE docs; DROP TABLE doc_versions; DROP TABLE task_lists; DROP TABLE task_places; DROP TABLE hill_items; DROP TABLE hill_updates; DROP TABLE gauges; DROP TABLE gauge_updates; DROP TABLE boosts; DROP INDEX events_boost_target; DROP TABLE project_versions; DROP INDEX tasks_version; ALTER TABLE tasks DROP COLUMN version; DROP TABLE anchoring_switches; DROP TABLE signoffs; DROP TABLE signoff_rounds; DROP TABLE signoff_answers; DROP TABLE signoff_policies; DROP TABLE member_keys; DROP TABLE device_trust; ALTER TABLE spaces DROP COLUMN high_security; ALTER TABLE nodes DROP COLUMN terminals; DROP TABLE sprint_schedules; DROP TABLE task_rules; DROP TABLE triage_settings; ALTER TABLE tasks DROP COLUMN triage; ALTER TABLE tasks DROP COLUMN triage_until;
             DROP TABLE task_view_follows; DROP TABLE task_views; DROP TABLE task_links; DROP INDEX tasks_number;
             ALTER TABLE tasks DROP COLUMN number; ALTER TABLE spaces DROP COLUMN task_prefix; ALTER TABLE spaces DROP COLUMN task_next;
             UPDATE meta SET v = '12' WHERE k = 'schema';
             DELETE FROM meta WHERE k = 'schema_numbering';
             DROP TABLE run_checks; DROP TABLE run_check_files; ALTER TABLE runs DROP COLUMN review_point;
             DROP TABLE commissions; DROP TABLE commission_runs; ALTER TABLE runs DROP COLUMN state_seq;
             DROP TABLE kept; DROP TABLE opened; DROP TABLE kept_marks; DROP TABLE kept_words;
             DROP INDEX events_post; DROP INDEX events_comment; DROP INDEX events_attach_target;
             DROP INDEX events_attach_file; DROP INDEX events_member; DROP INDEX events_author;
             DROP TABLE run_sandboxes; DROP TABLE fts_rows; DROP TABLE agent_policies; ALTER TABLE nodes DROP COLUMN isolation;
             ALTER TABLE tasks DROP COLUMN repeat; ALTER TABLE tasks DROP COLUMN repeat_of;
             ALTER TABLE tasks DROP COLUMN occurrence;
             DROP INDEX tasks_parent; ALTER TABLE tasks DROP COLUMN parent;
             ALTER TABLE tasks DROP COLUMN kind;
             DROP INDEX tasks_status_id; ALTER TABLE tasks DROP COLUMN status_id;
             ALTER TABLE tasks DROP COLUMN fields; DROP TABLE field_defs; DROP TABLE status_defs;
             DROP INDEX tasks_sprint; ALTER TABLE tasks DROP COLUMN sprint; DROP TABLE sprints;
             ALTER TABLE accounts DROP COLUMN avatar;
             DROP TABLE time_entries; ALTER TABLE tasks DROP COLUMN estimate_minutes;",
        )
        .unwrap();
    crate::schema::migrate(&host.conn).unwrap();
    // Continued from 9 and ran what came after it (10 time, 11 pictures,
    // 12 to 15 sprints, fields, epics, repeats, 16 run checks, 17 commissions,
    // 18 kept entries, 19 sandboxes and policies, 20 search rows, 21 log
    // indexes, 22 working copies, 23 task numbers, 24 task views, 25 triage, 26 schedules, 27 node terminals, 28 high-security spaces, 29 sign-offs, 30 proof switches, 31 versions, 32 documents, 33 progress).
    assert_eq!(latest, "33");
    assert_eq!(schema(&host), latest);
    // Once marked, a 12 is a real 12: it goes on from there (to 9 it
    // would fail, adding columns it has).
    host.conn
        .execute_batch(
            "DROP TABLE docs; DROP TABLE doc_versions; DROP TABLE task_lists; DROP TABLE task_places; DROP TABLE hill_items; DROP TABLE hill_updates; DROP TABLE gauges; DROP TABLE gauge_updates; DROP TABLE boosts; DROP INDEX events_boost_target; ALTER TABLE time_entries DROP COLUMN sent_by; ALTER TABLE time_entries DROP COLUMN day; ALTER TABLE time_entries DROP COLUMN origin; DROP TABLE project_versions; DROP INDEX tasks_version; ALTER TABLE tasks DROP COLUMN version; DROP TABLE anchoring_switches; DROP TABLE signoffs; DROP TABLE signoff_rounds; DROP TABLE signoff_answers; DROP TABLE signoff_policies; DROP TABLE member_keys; DROP TABLE device_trust; ALTER TABLE spaces DROP COLUMN high_security; ALTER TABLE nodes DROP COLUMN terminals; DROP TABLE sprint_schedules; DROP TABLE task_rules; DROP TABLE triage_settings; ALTER TABLE tasks DROP COLUMN triage; ALTER TABLE tasks DROP COLUMN triage_until;
             DROP TABLE task_view_follows; DROP TABLE task_views; DROP TABLE task_links; DROP INDEX tasks_number;
             ALTER TABLE tasks DROP COLUMN number; ALTER TABLE spaces DROP COLUMN task_prefix; ALTER TABLE spaces DROP COLUMN task_next;
             UPDATE meta SET v = '12' WHERE k = 'schema';
             ALTER TABLE tasks DROP COLUMN repeat; ALTER TABLE tasks DROP COLUMN repeat_of;
             ALTER TABLE tasks DROP COLUMN occurrence;
             DROP INDEX tasks_parent; ALTER TABLE tasks DROP COLUMN parent;
             ALTER TABLE tasks DROP COLUMN kind;
             DROP INDEX tasks_status_id; ALTER TABLE tasks DROP COLUMN status_id;
             ALTER TABLE tasks DROP COLUMN fields; DROP TABLE field_defs; DROP TABLE status_defs;
             DROP TABLE run_checks; DROP TABLE run_check_files; ALTER TABLE runs DROP COLUMN review_point;
             DROP TABLE commissions; DROP TABLE commission_runs; ALTER TABLE runs DROP COLUMN state_seq;
             DROP TABLE kept; DROP TABLE opened; DROP TABLE kept_marks; DROP TABLE kept_words;
             DROP INDEX events_post; DROP INDEX events_comment; DROP INDEX events_attach_target;
             DROP INDEX events_attach_file; DROP INDEX events_member; DROP INDEX events_author;
             DROP TABLE run_sandboxes; DROP TABLE fts_rows; DROP TABLE agent_policies; ALTER TABLE nodes DROP COLUMN isolation;",
        )
        .unwrap();
    crate::schema::migrate(&host.conn).unwrap();
    assert_eq!(schema(&host), latest);
}

fn sealed(u: &User, space: &str, op: Op, epoch: u64) -> Signed {
    let mut e = Event::new(space, &u.id, &u.key.public().id(), op.seal_view());
    e.e2ee = Some(blastfurnace_proto::e2ee::Sealed {
        epoch,
        ct: b64(b"not really an MLS message"),
    });
    e.sign(&u.key)
}

fn commit(u: &User, space: &str, epoch: u64, add: &[&User], remove: &[&User]) -> Signed {
    let ids = |v: &[&User]| v.iter().map(|w| w.key.public().id()).collect::<Vec<_>>();
    u.ev(
        space,
        Op::MlsCommit {
            epoch,
            commit: b64(b"commit"),
            welcome: (!add.is_empty()).then(|| b64(b"welcome")),
            add: ids(add),
            remove: ids(remove),
        },
    )
}

#[test]
fn encrypted_spaces_take_sealed_words_and_one_commit_per_epoch() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let mika = User::new(&s, "mika");
    s.host_apply(&aiko.ev(
        "s_board",
        Op::SpaceCreate {
            name: "Board".into(),
            topic: String::new(),
            space_kind: SpaceKind::Closed,
            project: false,
            e2ee: true,
        },
    ))
    .unwrap();
    assert_eq!(s.space_e2ee("s_board").unwrap(), Some(true));
    let r = s.mls_roster("s_board").unwrap();
    assert_eq!((r.epoch, r.devices.len()), (0, 1));
    add(&mut s, &aiko, "s_board", &ken);

    // Words must be sealed; a sealed op carries none.
    let e = s
        .host_apply(&aiko.ev("s_board", post("p_1", "Plain")))
        .unwrap_err();
    assert!(e.to_string().contains("sealed"), "{e}");
    s.host_apply(&sealed(&aiko, "s_board", post("p_1", "Plan"), 0))
        .unwrap();
    // Not in an ordinary space.
    space(&mut s, &aiko, "s_open");
    assert!(s
        .host_apply(&sealed(&aiko, "s_open", post("p_2", "x"), 0))
        .is_err());
    // Ken's device isn't in the group yet.
    let e = s
        .host_apply(&sealed(&ken, "s_board", post("p_3", "x"), 0))
        .unwrap_err();
    assert!(
        e.to_string()
            .contains("isn't in the space's encrypted group"),
        "{e}"
    );

    // Only members' devices are added; one commit per epoch.
    assert!(s
        .host_apply(&commit(&aiko, "s_board", 0, &[&mika], &[]))
        .is_err());
    s.host_apply(&commit(&aiko, "s_board", 0, &[&ken], &[]))
        .unwrap();
    let e = s
        .host_apply(&commit(&ken, "s_board", 0, &[], &[]))
        .unwrap_err();
    assert!(e.to_string().starts_with("e2ee_stale"), "{e}");
    assert_eq!(s.mls_roster("s_board").unwrap().epoch, 1);
    // Sealed for the old epoch: stale.
    let e = s
        .host_apply(&sealed(&aiko, "s_board", post("p_4", "x"), 0))
        .unwrap_err();
    assert!(e.to_string().starts_with("e2ee_stale"), "{e}");
    s.host_apply(&sealed(&ken, "s_board", post("p_4", "x"), 1))
        .unwrap();

    // A member still in the space can't be removed, and no one removes
    // themselves.
    assert!(s
        .host_apply(&commit(&aiko, "s_board", 1, &[], &[&ken]))
        .is_err());
    // Ken leaves: nothing is sealed until his device is out.
    s.host_apply(&aiko.ev(
        "s_board",
        Op::MemberRemove {
            account: ken.id.clone(),
        },
    ))
    .unwrap();
    assert_eq!(s.mls_roster("s_board").unwrap().leftovers.len(), 1);
    let e = s
        .host_apply(&sealed(&aiko, "s_board", post("p_5", "x"), 1))
        .unwrap_err();
    assert!(e.to_string().starts_with("e2ee_stale"), "{e}");
    assert!(s
        .host_apply(&commit(&aiko, "s_board", 1, &[], &[&aiko]))
        .is_err());
    s.host_apply(&commit(&aiko, "s_board", 1, &[], &[&ken]))
        .unwrap();
    s.host_apply(&sealed(&aiko, "s_board", post("p_5", "x"), 2))
        .unwrap();
    let r = s.mls_roster("s_board").unwrap();
    assert_eq!((r.epoch, r.devices.len(), r.leftovers.len()), (2, 1, 0));
    // Files aren't encrypted yet, so they can't be attached.
    let e = s
        .host_apply(&aiko.ev(
            "s_board",
            Op::Attach {
                target: "p_5".into(),
                file: FileRef {
                    id: "f_1".into(),
                    name: "plan.pdf".into(),
                    mime: "application/pdf".into(),
                    size: 10,
                    sha256: "0".repeat(64),
                    width: None,
                    height: None,
                },
                on: true,
            },
        ))
        .unwrap_err();
    assert!(e.to_string().contains("can't be attached"), "{e}");
}

#[test]
fn floor_pause_is_kept_and_reviews_requeue() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let mai = User::new(&s, "mai");
    let bot = User::new(&s, "bot");
    let lee = User::new(&s, "lee");
    space(&mut s, &aiko, "s_f");
    add(&mut s, &aiko, "s_f", &lee);
    add(&mut s, &aiko, "s_f", &ken);
    add(&mut s, &aiko, "s_f", &mai);
    add(&mut s, &aiko, "s_f", &bot);
    // Mai's second device: same account, not the node.
    let mai2 = User {
        id: mai.id.clone(),
        key: DeviceKey::generate(),
    };
    let pk = mai2.key.public();
    s.upsert_device(&DeviceInfo {
        id: pk.id(),
        account: mai.id.clone(),
        public: pk.to_b64(),
        name: "phone".into(),
        revoked: false,
    })
    .unwrap();
    s.host_apply(&ken.ev("s_f", post("p_f", "Flaky"))).unwrap();
    s.host_apply(&mai.ev(
        "s_f",
        Op::NodeSet {
            name: "Mac".into(),
            runners: vec!["codex".into()],
            accepting: true,
            isolation: vec![],
            terminals: None,
        },
    ))
    .unwrap();
    let node = mai.key.public().id();
    let run = |by: &User, state: RunState, result: Option<&str>| {
        by.ev(
            "s_f",
            Op::RunSet {
                run: "r_f".into(),
                post: "p_f".into(),
                request_comment: None,
                agent: bot.id.clone(),
                state,
                steps: vec![],
                summary: None,
                result_comment: result.map(Into::into),
                node: Some(node.clone()),
            },
        )
    };
    s.host_apply(&run(&ken, RunState::Queued, None)).unwrap();
    s.host_apply(&run(&mai, RunState::Running, None)).unwrap();
    // Who asked pauses; the node can't carry on, the node's owner can
    // resume from another device, and Lee (no part in it) can't.
    s.host_apply(&run(&ken, RunState::Paused, None)).unwrap();
    assert_eq!(s.runs_on_node(&node).unwrap()[0].state, "paused");
    assert!(s.host_apply(&run(&mai, RunState::Running, None)).is_err());
    s.host_apply(&run(&mai2, RunState::Queued, None)).unwrap();
    s.host_apply(&run(&mai2, RunState::Paused, None)).unwrap();
    let e = s
        .host_apply(&run(&lee, RunState::Queued, None))
        .unwrap_err();
    assert!(e.to_string().starts_with("forbidden"), "{e}");
    s.host_apply(&run(&ken, RunState::Queued, None)).unwrap();
    let floor = s.floor_runs(&ken.id, &FloorQuery::default()).unwrap();
    assert_eq!(floor[0].runner, "codex");
    assert_eq!(floor[0].node_name.as_deref(), Some("Mac"));

    // Artifacts from the node; not from Lee.
    let art = |by: &User| {
        by.ev(
            "s_f",
            Op::RunArtifacts {
                run: "r_f".into(),
                artifacts: vec![RunArtifact {
                    kind: "diff".into(),
                    title: "Diff".into(),
                    url: Some("https://example.com/d".into()),
                    post: None,
                    comment: None,
                    file: None,
                    sha256: None,
                }],
            },
        )
    };
    s.host_apply(&art(&mai)).unwrap();
    s.host_apply(&art(&mai)).unwrap();
    assert!(s.host_apply(&art(&lee)).is_err());

    // A review needs a finished run with a result, by who asked.
    let review = |by: &User, verdict: ReviewVerdict, rc: Option<&str>| {
        by.ev(
            "s_f",
            Op::RunReview {
                run: "r_f".into(),
                verdict,
                note: None,
                request_comment: rc.map(Into::into),
                at: None,
                notes: vec![],
            },
        )
    };
    assert!(s
        .host_apply(&review(&ken, ReviewVerdict::Accepted, None))
        .is_err());
    s.host_apply(&mai.ev("s_f", comment("c_res", "p_f", None, "Done")))
        .unwrap();
    s.host_apply(&run(&mai, RunState::Running, None)).unwrap();
    s.host_apply(&run(&mai, RunState::Done, Some("c_res")))
        .unwrap();
    let f = s.review_inbox(&ken.id).unwrap();
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].state, "review");
    assert_eq!(f[0].artifacts.len(), 2, "one diff (once) and the result");
    assert!(s
        .host_apply(&review(&mai, ReviewVerdict::Accepted, None))
        .is_err());
    s.host_apply(&ken.ev("s_f", comment("c_again", "p_f", None, "@bot again")))
        .unwrap();
    s.host_apply(&review(&ken, ReviewVerdict::SentBack, Some("c_again")))
        .unwrap();
    let r = s.run("r_f").unwrap().unwrap();
    assert_eq!(r.state, "queued");
    assert_eq!(r.request_comment.as_deref(), Some("c_again"));
    assert!(s.review_inbox(&ken.id).unwrap().is_empty());
    s.host_apply(&run(&mai, RunState::Done, Some("c_res")))
        .unwrap();
    assert_eq!(s.review_inbox(&ken.id).unwrap().len(), 1);
    s.host_apply(&review(&ken, ReviewVerdict::Accepted, None))
        .unwrap();
    assert!(s.review_inbox(&ken.id).unwrap().is_empty());
    let f = s.floor_runs(&ken.id, &FloorQuery::default()).unwrap();
    assert_eq!(f[0].state, "done");
    assert_eq!(f[0].review.as_ref().unwrap().state, "accepted");
}

#[path = "commissions_tests.rs"]
mod commissions_tests;
#[path = "docs_tests.rs"]
mod docs_tests;
#[path = "isolation_tests.rs"]
mod isolation_tests;
#[path = "roles_tests.rs"]
mod roles_tests;
#[path = "signoffs_tests.rs"]
mod signoffs_tests;

fn time_on(
    entry: &str,
    task: Option<&str>,
    post: Option<&str>,
    at: i64,
    minutes: Option<u32>,
) -> Op {
    Op::TimeSet {
        entry: entry.into(),
        task: task.map(str::to_string),
        post: post.map(str::to_string),
        started_at: at,
        minutes,
        note: String::new(),
    }
}

#[test]
fn time_entries_follow_the_rules_on_every_replica() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_a");
    space(&mut s, &aiko, "s_b");
    add(&mut s, &aiko, "s_a", &ken);
    add(&mut s, &aiko, "s_b", &ken);
    s.host_apply(&aiko.ev("s_a", post("p_1", "Launch")))
        .unwrap();
    s.host_apply(&aiko.ev("s_b", post("p_2", "Other"))).unwrap();
    s.host_apply(&aiko.ev("s_a", task("t_1", "Build", None, None)))
        .unwrap();
    let now = now_ms();
    // A running timer in one space blocks a second one anywhere.
    s.host_apply(&ken.ev("s_a", time_on("te_1", Some("t_1"), None, now, None)))
        .unwrap();
    let e = s
        .host_apply(&ken.ev("s_b", time_on("te_2", None, Some("p_2"), now, None)))
        .unwrap_err();
    assert!(e.to_string().contains("timer running"), "{e}");
    // Stopping it frees the way; a stopped timer can't run again.
    s.host_apply(&ken.ev("s_a", time_on("te_1", Some("t_1"), None, now, Some(5))))
        .unwrap();
    s.host_apply(&ken.ev("s_b", time_on("te_2", None, Some("p_2"), now, None)))
        .unwrap();
    assert!(s
        .host_apply(&ken.ev("s_a", time_on("te_1", Some("t_1"), None, now, None)))
        .is_err());
    // Only the author changes an entry.
    let e = s
        .host_apply(&aiko.ev("s_a", time_on("te_1", Some("t_1"), None, now, Some(9))))
        .unwrap_err();
    assert!(e.to_string().starts_with("forbidden"), "{e}");
    // The task's post, not another; the task's space, not another.
    assert!(s
        .host_apply(&ken.ev(
            "s_a",
            time_on("te_3", Some("t_1"), Some("p_2"), now, Some(5))
        ))
        .is_err());
    assert!(s
        .host_apply(&ken.ev("s_b", time_on("te_3", Some("t_1"), None, now, Some(5))))
        .is_err());
    // Limits: minutes 1..1440, a start not in the future nor over a year ago.
    for (at, m) in [
        (now, 0),
        (now, 1441),
        (now + 3_600_000, 5),
        (now - 400 * 86_400_000, 5),
    ] {
        assert!(s
            .host_apply(&ken.ev("s_a", time_on("te_4", Some("t_1"), None, at, Some(m))))
            .is_err());
    }
    // Neither task nor post.
    assert!(s
        .host_apply(&ken.ev("s_a", time_on("te_4", None, None, now, Some(5))))
        .is_err());
    // An estimate is kept when a task is re-saved without it, and cleared
    // on request.
    let mut t = task("t_1", "Build", None, None);
    if let Op::TaskSet {
        estimate_minutes, ..
    } = &mut t
    {
        *estimate_minutes = Some(600);
    }
    s.host_apply(&aiko.ev("s_a", t)).unwrap();
    s.host_apply(&aiko.ev("s_a", task("t_1", "Build it", None, None)))
        .unwrap();
    assert_eq!(s.task_plan("t_1").unwrap().estimate_minutes, Some(600));

    // Every replica ends with the same entries.
    let mut replica = replica_of(&s);
    for e in s.events_for(&ken.id, 0, 1000).unwrap() {
        replica.replica_apply(&e).unwrap();
    }
    let f = TimeFilter::default();
    let host_view = s.time_entries(&ken.id, &f, now).unwrap();
    let replica_view = replica.time_entries(&ken.id, &f, now).unwrap();
    assert_eq!(host_view.len(), 2);
    assert_eq!(
        host_view
            .iter()
            .map(|e| (&e.id, e.minutes, e.running))
            .collect::<Vec<_>>(),
        replica_view
            .iter()
            .map(|e| (&e.id, e.minutes, e.running))
            .collect::<Vec<_>>()
    );
    s.host_apply(&aiko.ev(
        "s_a",
        planned(
            task("t_1", "Build", None, None),
            None,
            None,
            &["estimate_minutes"],
        ),
    ))
    .unwrap();
    assert_eq!(s.task_plan("t_1").unwrap().estimate_minutes, None);

    // Deleting: not someone else's without manage.posts; the owner may.
    let mai = User::new(&s, "mai");
    add(&mut s, &aiko, "s_a", &mai);
    let e = s
        .host_apply(&mai.ev(
            "s_a",
            Op::TimeDelete {
                entry: "te_1".into(),
            },
        ))
        .unwrap_err();
    assert!(e.to_string().starts_with("forbidden"), "{e}");
    assert!(s
        .host_apply(&ken.ev(
            "s_b",
            Op::TimeDelete {
                entry: "te_1".into()
            }
        ))
        .is_err());
    s.host_apply(&aiko.ev(
        "s_a",
        Op::TimeDelete {
            entry: "te_1".into(),
        },
    ))
    .unwrap();
    assert!(s.time_entry_owner(&ken.id, "te_1").unwrap().is_none());
}

/// Every post and comment writes to the search index; doing so must not
/// read all of it (it did, so each write took longer than the last).
#[test]
fn writing_words_doesnt_read_the_whole_search_index() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    space(&mut s, &aiko, "s_1");
    s.host_apply(&aiko.ev("s_1", post("p_1", "anvil one")))
        .unwrap();
    s.host_apply(&aiko.ev("s_1", comment("c_1", "p_1", None, "bellows two")))
        .unwrap();
    let plan: Vec<String> = s
        .conn()
        .prepare(
            "EXPLAIN QUERY PLAN DELETE FROM fts
             WHERE rowid = (SELECT row FROM fts_rows WHERE target = 'p_1')",
        )
        .unwrap()
        .query_map([], |r| r.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // fts5 names the constraint it was given: `=` is one row, none is all.
    assert!(
        plan.iter().any(|l| l.contains("VIRTUAL TABLE INDEX 0:=")),
        "{plan:?}"
    );
    let hits = |s: &Store, w: &str| -> i64 {
        s.conn()
            .query_row("SELECT count(*) FROM fts WHERE fts MATCH ?1", [w], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!((hits(&s, "anvil"), hits(&s, "bellows")), (1, 1));
    // Changed words replace the old ones, and deleted ones are gone.
    s.host_apply(&aiko.ev(
        "s_1",
        Op::CommentEdit {
            comment: "c_1".into(),
            body: "hammer three".into(),
        },
    ))
    .unwrap();
    assert_eq!((hits(&s, "bellows"), hits(&s, "hammer")), (0, 1));
    s.host_apply(&aiko.ev(
        "s_1",
        Op::Delete {
            target: "c_1".into(),
        },
    ))
    .unwrap();
    assert_eq!(hits(&s, "hammer"), 0);
    let left: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM fts_rows", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 1);
}
#[path = "security_tests.rs"]
mod security_tests;

#[test]
fn proofs_switches_are_the_admins_and_keep_their_history() {
    use blastfurnace_proto::{ProofMode, ProofSection};
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_work");
    add(&mut s, &aiko, "s_work", &ken);
    let set = |section, mode, note: &str| Op::AnchoringSet {
        section,
        mode,
        note: note.into(),
    };
    let e = s
        .host_apply(&ken.ev("s_work", set(None, Some(ProofMode::Off), "")))
        .unwrap_err();
    assert!(e.to_string().contains("only space admins"), "{e}");
    s.host_apply(&aiko.ev("s_work", set(None, Some(ProofMode::Off), "quiet")))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_work",
        set(Some(ProofSection::Forecourt), Some(ProofMode::All), ""),
    ))
    .unwrap();
    s.host_apply(&aiko.ev("s_work", set(None, None, "")))
        .unwrap();
    let v = s.anchoring_switches("s_work").unwrap();
    assert_eq!(
        v.iter().map(|x| (x.section, x.mode)).collect::<Vec<_>>(),
        vec![
            (None, Some(ProofMode::Off)),
            (Some(ProofSection::Forecourt), Some(ProofMode::All)),
            (None, None)
        ]
    );
    assert_eq!((v[0].note.as_str(), v[0].by == aiko.id), ("quiet", true));
    assert!(set(None, None, &"x".repeat(501)).validate().is_err());

    // Encrypted spaces: the switch, but no words in the clear.
    s.host_apply(&aiko.ev(
        "s_sealed",
        Op::SpaceCreate {
            name: "Board".into(),
            topic: String::new(),
            space_kind: SpaceKind::Closed,
            project: false,
            e2ee: true,
        },
    ))
    .unwrap();
    let e = s
        .host_apply(&aiko.ev("s_sealed", set(None, Some(ProofMode::Off), "words")))
        .unwrap_err();
    assert!(e.to_string().contains("e2ee"), "{e}");
    s.host_apply(&aiko.ev("s_sealed", set(None, Some(ProofMode::Off), "")))
        .unwrap();
}

/// Task lists, the hill, the gauge, boosts and time for others: what each
/// may do, and that every replica ends up the same.
#[test]
fn progress_follows_the_rules_on_every_replica() {
    use blastfurnace_proto::origin::Origin;
    use blastfurnace_proto::progress::Health;
    let mut s = Store::memory().unwrap();
    let [aiko, ken, guest, bot] = ["aiko", "ken", "guest", "bot"].map(|h| User::new(&s, h));
    space(&mut s, &aiko, "s_a");
    space(&mut s, &aiko, "s_b");
    add(&mut s, &aiko, "s_a", &ken);
    for (u, role) in [(&guest, Role::Guest), (&bot, Role::Agent)] {
        s.host_apply(&aiko.ev(
            "s_a",
            Op::MemberSet {
                account: u.id.clone(),
                role,
            },
        ))
        .unwrap();
    }
    s.host_apply(&aiko.ev("s_a", post("p_1", "Site"))).unwrap();
    s.host_apply(&ken.ev("s_a", comment("c_1", "p_1", None, "done!")))
        .unwrap();
    let no = |s: &mut Store, e: Signed, why: &str| {
        let e = s.host_apply(&e).unwrap_err().to_string();
        assert!(e.contains(why), "{e} / {why}");
    };
    let list = |id: &str, parent: Option<&str>, position| Op::TaskListSet {
        list: id.into(),
        name: format!("List {id}"),
        note: String::new(),
        color: "#aabbcc".into(),
        parent: parent.map(Into::into),
        position,
        post: None,
        archived: false,
        removed: false,
    };
    // Lists: in order, one level of groups, not for guests.
    s.host_apply(&ken.ev("s_a", list("tl_2", None, 20)))
        .unwrap();
    s.host_apply(&ken.ev("s_a", list("tl_1", None, 10)))
        .unwrap();
    s.host_apply(&ken.ev("s_a", list("tl_g", Some("tl_1"), 5)))
        .unwrap();
    no(
        &mut s,
        ken.ev("s_a", list("tl_x", Some("tl_g"), 5)),
        "groups of its own",
    );
    no(&mut s, guest.ev("s_a", list("tl_x", None, 5)), "forbidden");
    no(
        &mut s,
        aiko.ev("s_b", list("tl_1", None, 5)),
        "another space",
    );
    let rows = s.task_lists(&aiko.id, Some("s_a"), false).unwrap();
    let ids: Vec<&str> = rows.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["tl_1", "tl_g", "tl_2"]);

    // The hill.
    let track = |item: &str, list: &str, removed| Op::HillSet {
        item: item.into(),
        task: None,
        list: Some(list.into()),
        version: None,
        removed,
    };
    let mv = |id: &str, at: &[(&str, u8)], note: &str, post: Option<&str>, from| Op::HillMove {
        update: id.into(),
        positions: at.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        note: note.into(),
        post: post.map(Into::into),
        from,
    };
    s.host_apply(&ken.ev("s_a", track("hi_1", "tl_1", false)))
        .unwrap();
    s.host_apply(&ken.ev("s_a", track("hi_2", "tl_2", false)))
        .unwrap();
    no(
        &mut s,
        ken.ev("s_a", track("hi_3", "tl_1", false)),
        "on the hill already",
    );
    no(
        &mut s,
        ken.ev("s_a", mv("hu_0", &[("hi_9", 5)], "", None, None)),
        "isn't on this hill",
    );
    no(
        &mut s,
        ken.ev("s_a", mv("hu_0", &[], "", None, None)),
        "what moved",
    );
    s.host_apply(&ken.ev("s_a", mv("hu_1", &[("hi_1", 40)], "Going well", None, None)))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_a",
        mv("hu_2", &[("hi_1", 70), ("hi_2", 10)], "", None, None),
    ))
    .unwrap();
    let h = s.hill(&ken.id, "s_a", now_ms()).unwrap();
    assert_eq!(
        h.items.iter().map(|i| i.position).collect::<Vec<_>>(),
        [70, 10]
    );
    let d = &h.latest.as_ref().unwrap().dots;
    assert_eq!((d[0].was, d[0].position, d[1].was), (40, 70, 0));
    assert!(
        !h.stale
            && s.hill(&ken.id, "s_a", now_ms() + HILL_STALE_MS + 1)
                .unwrap()
                .stale
    );
    // A note is its author's to change; anyone may start the talk.
    no(
        &mut s,
        aiko.ev("s_a", mv("hu_1", &[], "No", None, None)),
        "forbidden",
    );
    s.host_apply(&aiko.ev("s_a", mv("hu_1", &[], "Going well", Some("p_1"), None)))
        .unwrap();
    s.host_apply(&ken.ev(
        "s_a",
        mv("hu_1", &[("hi_1", 3)], "Going very well", None, None),
    ))
    .unwrap();
    let old = s
        .hill_history(&ken.id, "s_a", None, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        (old.note.as_str(), old.post.as_deref(), old.comments),
        ("Going very well", Some("p_1"), 1)
    );
    assert_eq!(
        s.hill(&ken.id, "s_a", now_ms()).unwrap().items[0].position,
        70
    );
    // Brought from elsewhere: only by an integration, in its own time, and
    // it doesn't undo what was moved here since.
    let origin = |name: &str, at| {
        Some(Origin {
            person: None,
            name: name.into(),
            at,
            url: Some("https://example.com/1".into()),
        })
    };
    let then = 1_600_000_000_000;
    no(
        &mut s,
        ken.ev(
            "s_a",
            mv("hu_3", &[("hi_1", 1)], "", None, origin("Yui", then)),
        ),
        "only an integration",
    );
    s.host_apply(&bot.ev(
        "s_a",
        mv("hu_3", &[("hi_1", 1)], "Old", None, origin("Yui", then)),
    ))
    .unwrap();
    assert_eq!(
        s.hill(&ken.id, "s_a", now_ms()).unwrap().items[0].position,
        70
    );
    let old = s
        .hill_history(&ken.id, "s_a", None, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        (old.by.name.as_str(), old.at, old.by.id.as_str()),
        ("Yui", then, "name:Yui")
    );
    assert_eq!(old.brought.unwrap().by, bot.id);
    // An owner can't, unless it is the server's own account.
    let theirs = || mv("hu_4", &[("hi_1", 2)], "", None, origin("Yui", then + 1));
    no(&mut s, aiko.ev("s_a", theirs()), "only an integration");
    s.meta_set(INTEGRATION_KEY, &aiko.id).unwrap();
    s.host_apply(&aiko.ev("s_a", theirs())).unwrap();
    s.meta_set(INTEGRATION_KEY, &bot.id).unwrap();
    // Guests don't see hills.
    assert!(s.hill(&guest.id, "s_a", now_ms()).is_err());
    assert!(s.hills(&guest.id, now_ms()).unwrap().is_empty());
    assert_eq!(s.hills(&ken.id, now_ms()).unwrap().len(), 1);
    assert!(s
        .hills(&ken.id, now_ms() + HILL_OLD_MS + 1)
        .unwrap()
        .is_empty());

    // The gauge: guests see it, admins hide it.
    let gauge = |id: &str, position, status| Op::GaugeMove {
        update: id.into(),
        position,
        status,
        note: "n".into(),
        post: None,
        from: None,
    };
    s.host_apply(&ken.ev("s_a", gauge("gu_1", 30, Health::OnTrack)))
        .unwrap();
    s.host_apply(&ken.ev("s_a", gauge("gu_2", 35, Health::OffTrack)))
        .unwrap();
    s.host_apply(&aiko.ev("s_b", gauge("gu_3", 5, Health::AtRisk)))
        .unwrap();
    no(
        &mut s,
        guest.ev("s_a", gauge("gu_4", 35, Health::AtRisk)),
        "forbidden",
    );
    no(
        &mut s,
        ken.ev("s_a", Op::GaugeSet { on: false }),
        "only space admins",
    );
    let g: Vec<String> = s
        .gauges(&aiko.id)
        .unwrap()
        .into_iter()
        .map(|g| g.space)
        .collect();
    assert_eq!(g, ["s_a", "s_b"]);
    assert_eq!(
        s.gauge(&guest.id, "s_a").unwrap().latest.unwrap().position,
        35
    );
    no(
        &mut s,
        guest.ev(
            "s_a",
            Op::GaugeRemove {
                update: "gu_2".into(),
            },
        ),
        "forbidden",
    );
    s.host_apply(&aiko.ev(
        "s_a",
        Op::GaugeRemove {
            update: "gu_2".into(),
        },
    ))
    .unwrap();
    assert_eq!(
        s.gauge(&ken.id, "s_a").unwrap().latest.unwrap().position,
        30
    );
    s.host_apply(&aiko.ev("s_a", Op::GaugeSet { on: false }))
        .unwrap();
    assert!(!s.gauge(&ken.id, "s_a").unwrap().on);

    // Boosts: two with the same words stay two.
    let boost = |id: &str, target: &str, from| Op::BoostAdd {
        boost: id.into(),
        target: target.into(),
        text: "Way to go".into(),
        from,
    };
    s.host_apply(&aiko.ev("s_a", boost("bo_1", "c_1", None)))
        .unwrap();
    s.host_apply(&bot.ev("s_a", boost("bo_2", "c_1", origin("Yui", then))))
        .unwrap();
    s.host_apply(&bot.ev("s_a", boost("bo_3", "c_1", origin("Hana", then))))
        .unwrap();
    s.host_apply(&guest.ev("s_a", boost("bo_4", "p_1", None)))
        .unwrap();
    no(
        &mut s,
        aiko.ev("s_b", boost("bo_5", "c_1", None)),
        "nothing to boost",
    );
    let got = s.boosts_received(&ken.id, None, 10).unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(
        (got[0].boost.by.id.as_str(), got[0].about.as_str()),
        (aiko.id.as_str(), "done!")
    );
    no(
        &mut s,
        guest.ev(
            "s_a",
            Op::BoostRemove {
                boost: "bo_1".into(),
            },
        ),
        "forbidden",
    );
    s.host_apply(&aiko.ev(
        "s_a",
        Op::BoostRemove {
            boost: "bo_1".into(),
        },
    ))
    .unwrap();
    assert_eq!(s.boosts_received(&ken.id, None, 10).unwrap().len(), 2);

    // Time: for a colleague, on the space, from elsewhere.
    let time = |id: &str, person: Option<&User>, post: Option<&str>, minutes, from| Op::TimeAdd {
        entry: id.into(),
        person: person.map(|p| p.id.clone()),
        task: None,
        post: post.map(Into::into),
        started_at: now_ms() - 60_000,
        minutes,
        day: Some("2026-12-01".into()),
        note: "n".into(),
        from,
    };
    s.host_apply(&aiko.ev("s_a", time("te_1", Some(&ken), None, 60, None)))
        .unwrap();
    s.host_apply(&ken.ev("s_a", time("te_1", Some(&ken), Some("p_1"), 90, None)))
        .unwrap();
    s.host_apply(&bot.ev("s_a", time("te_2", None, None, 9000, origin("Yui", then))))
        .unwrap();
    no(
        &mut s,
        aiko.ev("s_a", time("te_3", Some(&guest), None, 60, None)),
        "not guests",
    );
    no(
        &mut s,
        guest.ev("s_a", time("te_3", None, None, 60, None)),
        "forbidden",
    );
    no(
        &mut s,
        aiko.ev("s_a", time("te_3", None, None, 9000, None)),
        "minutes is 1 to 1440",
    );
    let f = TimeFilter::default();
    let rows = s.time_entries(&aiko.id, &f, now_ms()).unwrap();
    assert_eq!(rows.len(), 2);
    let one = rows.iter().find(|e| e.id == "te_1").unwrap();
    assert_eq!(
        (one.minutes, one.post.as_str(), &one.person.id),
        (90, "p_1", &ken.id)
    );
    assert_eq!(one.logged_by.as_ref().unwrap().id, aiko.id);
    assert_eq!(
        rows.iter().find(|e| e.id == "te_2").unwrap().person.name,
        "Yui"
    );
    assert!(s.time_entries(&guest.id, &f, now_ms()).unwrap().is_empty());
    let days = s
        .time_report(&aiko.id, None, None, "day", 0, now_ms() + 1, 0, now_ms())
        .unwrap();
    assert_eq!(
        (days[0].key.as_str(), days[0].minutes),
        ("2026-12-01", 9090)
    );

    // Lists go; what was in them stays.
    let mut gone = list("tl_1", None, 0);
    if let Op::TaskListSet { removed, .. } = &mut gone {
        *removed = true;
    }
    s.host_apply(&ken.ev("s_a", gone)).unwrap();
    assert_eq!(s.hill(&ken.id, "s_a", now_ms()).unwrap().items.len(), 1);

    // A deleted comment takes its boosts' words along, in the log too.
    s.host_apply(&ken.ev(
        "s_a",
        Op::Delete {
            target: "c_1".into(),
        },
    ))
    .unwrap();
    let log = s.events_for(&aiko.id, 0, 1000).unwrap();
    let words = |l: &[LogEntry]| {
        serde_json::to_string(l)
            .unwrap()
            .matches("Way to go")
            .count()
    };
    assert_eq!(words(&log), 1, "only the post's boost is left");
    let mut replica = replica_of(&s);
    for e in &log {
        replica.replica_apply(e).unwrap();
    }
    let show = |s: &Store| {
        serde_json::json!([
            s.task_lists(&aiko.id, None, true).unwrap(),
            s.hill_history(&aiko.id, "s_a", None, 50).unwrap(),
            s.hill(&aiko.id, "s_a", 0).unwrap(),
            s.gauges(&aiko.id).unwrap(),
            s.gauge_history(&aiko.id, "s_a", None, 50).unwrap(),
            s.time_entries(&aiko.id, &TimeFilter::default(), 0).unwrap(),
            s.boosts_received(&aiko.id, None, 50).unwrap(),
        ])
    };
    assert_eq!(show(&s), show(&replica));
}
