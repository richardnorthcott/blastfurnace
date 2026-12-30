// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Agents' policies and nodes' isolation (feature `isolation`): who may set
//! a policy, that an agent never can (on every replica), and that every
//! replica shows the same.

use super::*;
use blastfurnace_proto::policy::{Gap, Level, Network, NetworkKind, Offer, Policy};

const S: &str = "s_iso";

fn agent(s: &Store, u: &User) {
    s.upsert_account(&AccountInfo {
        id: u.id.clone(),
        handle: u.id[2..].into(),
        name: u.id.clone(),
        agent: true,
        avatar: None,
    })
    .unwrap();
}

fn join(s: &mut Store, by: &User, who: &User, role: Role) {
    s.host_apply(&by.ev(
        S,
        Op::MemberSet {
            account: who.id.clone(),
            role,
        },
    ))
    .unwrap();
}

fn tight() -> Policy {
    Policy {
        isolation_min: Some(Level::Process),
        network: Some(Network::Named(NetworkKind::None)),
        max_minutes: Some(30),
        ..Default::default()
    }
}

fn set(agent: &User, p: Policy) -> Op {
    Op::AgentPolicySet {
        agent: agent.id.clone(),
        policy: p,
    }
}

#[test]
fn space_admins_set_policies_agents_never() {
    let mut s = Store::memory().unwrap();
    let (aiko, ken, bot, bot2) = (
        User::new(&s, "aiko"),
        User::new(&s, "ken"),
        User::new(&s, "bot"),
        User::new(&s, "bot2"),
    );
    agent(&s, &bot);
    agent(&s, &bot2);
    space(&mut s, &aiko, S);
    join(&mut s, &aiko, &ken, Role::Member);
    join(&mut s, &aiko, &bot, Role::Agent);
    join(&mut s, &aiko, &bot2, Role::Agent);
    // A member isn't an admin.
    let e = s
        .host_apply(&ken.ev(S, set(&bot, tight())))
        .unwrap_err()
        .to_string();
    assert!(e.contains("space admins"), "{e}");
    // An agent can't set its own, nor another agent's.
    let e = s
        .host_apply(&bot.ev(S, set(&bot, Policy::default())))
        .unwrap_err()
        .to_string();
    assert!(e.contains("an agent can't"), "{e}");
    let e = s
        .host_apply(&bot.ev(S, set(&bot2, Policy::default())))
        .unwrap_err()
        .to_string();
    assert!(e.contains("an agent can't"), "{e}");
    // A person isn't given a policy.
    let e = s
        .host_apply(&aiko.ev(S, set(&ken, tight())))
        .unwrap_err()
        .to_string();
    assert!(e.contains("isn't an agent"), "{e}");
    // The owner sets one; a bad path is refused before it's applied.
    s.host_apply(&aiko.ev(S, set(&bot, tight()))).unwrap();
    let bad = Policy {
        files: Some(blastfurnace_proto::policy::Files {
            read: Some(vec!["../other-repo".into()]),
            write: None,
        }),
        ..Default::default()
    };
    assert!(set(&bot, bad).validate().is_err());
    let rows = s.agent_policies(S, Some(&bot.id)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].policy, tight());
    assert_eq!(rows[0].set_by, aiko.id);

    // Every replica shows the same policy.
    let mut replica = replica_of(&s);
    let log = s.events_for(&aiko.id, 0, 1000).unwrap();
    for e in &log {
        replica.replica_apply(e).unwrap();
    }
    assert_eq!(
        replica.agent_policies(S, None).unwrap(),
        s.agent_policies(S, None).unwrap()
    );

    // An agent's policy event is refused by a replica even if a host
    // passed it on.
    let mut entry = log.last().unwrap().clone();
    entry.seq += 1;
    entry.event = bot.ev(S, set(&bot, Policy::default()));
    let e = replica.replica_apply(&entry).unwrap_err().to_string();
    assert!(e.contains("an agent can't"), "{e}");
    assert_eq!(
        replica.agent_policies(S, Some(&bot.id)).unwrap()[0].policy,
        tight()
    );
}

#[test]
fn nodes_show_their_isolation() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    space(&mut s, &aiko, S);
    let offers = vec![
        Offer {
            level: Level::Process,
            backend: "sandbox-exec".into(),
            ready: true,
            reason: None,
            gaps: vec![Gap::because("memory: not capped", "it can't")],
        },
        Offer {
            level: Level::Account,
            backend: "account".into(),
            ready: false,
            reason: Some("no account".into()),
            gaps: vec![],
        },
    ];
    s.host_apply(&aiko.ev(
        S,
        Op::NodeSet {
            name: "Mac".into(),
            runners: vec!["shell".into()],
            accepting: true,
            isolation: offers.clone(),
            terminals: None,
        },
    ))
    .unwrap();
    let n = s.nodes(&aiko.id, Some(S)).unwrap();
    assert_eq!(n[0].isolation, offers);
    let v = serde_json::to_value(&n[0]).unwrap();
    assert_eq!(v["isolation"][0]["level"], "process");
    assert_eq!(v["isolation"][0]["gaps"][0]["reason"], "it can't");
    assert_eq!(v["isolation"][1]["reason"], "no account");
}

/// Run `r_i` of the agent `bot`, asked for by `aiko` and placed on `ken`'s
/// node: (store, aiko, ken, bot).
fn placed() -> (Store, User, User, User) {
    let mut s = Store::memory().unwrap();
    let (aiko, ken, bot) = (
        User::new(&s, "aiko"),
        User::new(&s, "ken"),
        User::new(&s, "bot"),
    );
    agent(&s, &bot);
    space(&mut s, &aiko, S);
    join(&mut s, &aiko, &ken, Role::Member);
    join(&mut s, &aiko, &bot, Role::Agent);
    s.host_apply(&ken.ev(S, post("p_i", "Fix it"))).unwrap();
    s.host_apply(&ken.ev(
        S,
        Op::NodeSet {
            name: "Mac".into(),
            runners: vec!["shell".into()],
            accepting: true,
            isolation: vec![],
            terminals: None,
        },
    ))
    .unwrap();
    let node = ken.key.public().id();
    s.host_apply(&aiko.ev(
        S,
        Op::RunSet {
            run: "r_i".into(),
            post: "p_i".into(),
            request_comment: None,
            agent: bot.id.clone(),
            state: RunState::Queued,
            steps: vec![],
            summary: None,
            result_comment: None,
            node: Some(node),
        },
    ))
    .unwrap();
    (s, aiko, ken, bot)
}

#[test]
fn only_the_node_says_what_it_enforced_and_it_stays() {
    use blastfurnace_proto::policy::{Enforced, Gap};
    let (mut s, aiko, ken, bot) = placed();
    let mut e = Enforced::new(Level::Process, "sandbox-exec", "none");
    e.gaps.push(Gap::because(
        "memory_gb isn't enforced",
        "sandbox-exec can't enforce it",
    ));
    let say = |state: &str, enforced: Option<Enforced>| Op::RunSandbox {
        run: "r_i".into(),
        sandbox: "iso_i".into(),
        name: "This node (sandbox-exec)".into(),
        local: true,
        state: state.into(),
        ends_at: None,
        skills: vec![],
        left: None,
        enforced,
        worktree: None,
    };
    // Not who asked, nor the agent: only the node.
    let err = s
        .host_apply(&aiko.ev(S, say("running", Some(e.clone()))))
        .unwrap_err()
        .to_string();
    assert!(err.contains("only the node"), "{err}");
    assert!(s
        .host_apply(&bot.ev(S, say("running", Some(e.clone()))))
        .is_err());
    s.host_apply(&ken.ev(S, say("running", Some(e.clone()))))
        .unwrap();
    // "gone" without it keeps what was enforced.
    s.host_apply(&ken.ev(S, say("gone", None))).unwrap();
    let w = s.run_work("r_i").unwrap();
    assert!(
        w.sandbox.is_none(),
        "no sandbox of its own: only `enforced`"
    );
    let v = w.enforced.unwrap();
    assert_eq!(v["isolation"]["level"], "process");
    assert_eq!(v["gaps"][0]["reason"], "sandbox-exec can't enforce it");
    // A bad level is refused before it's applied.
    let mut bad = e;
    bad.isolation.level = "magic".into();
    assert!(say("running", Some(bad)).validate().is_err());
}

#[test]
fn a_runs_working_copy_is_said_by_its_node_and_kept_until_it_starts_again() {
    use blastfurnace_proto::RunWorktree;
    let (mut s, aiko, ken, _) = placed();
    let copy = RunWorktree {
        kind: "clone".into(),
        branch: "blastfurnace/fix-1".into(),
        base: "main".into(),
        dirty: 0,
        ahead: 0,
        removed: false,
    };
    let say = |state: &str, worktree: Option<RunWorktree>| Op::RunSandbox {
        run: "r_i".into(),
        sandbox: "iso_i".into(),
        name: "This node".into(),
        local: true,
        state: state.into(),
        ends_at: None,
        skills: vec![],
        left: None,
        enforced: None,
        worktree,
    };
    assert!(s
        .host_apply(&aiko.ev(S, say("running", Some(copy.clone()))))
        .is_err());
    s.host_apply(&ken.ev(S, say("running", Some(copy.clone()))))
        .unwrap();
    let done = RunWorktree {
        dirty: 2,
        ahead: 1,
        ..copy.clone()
    };
    s.host_apply(&ken.ev(S, say("gone", Some(done.clone()))))
        .unwrap();
    assert_eq!(s.run_work("r_i").unwrap().worktree, Some(done.clone()));
    s.host_apply(&ken.ev(S, say("gone", None))).unwrap();
    assert_eq!(s.run_work("r_i").unwrap().worktree, Some(done));
    // An older worker, or a folder with no repository.
    s.host_apply(&ken.ev(S, say("running", None))).unwrap();
    assert_eq!(s.run_work("r_i").unwrap().worktree, None);
    for bad in [
        RunWorktree {
            kind: "folder".into(),
            ..copy.clone()
        },
        RunWorktree {
            branch: String::new(),
            ..copy.clone()
        },
        RunWorktree {
            base: "x".repeat(256),
            ..copy
        },
    ] {
        assert!(say("running", Some(bad)).validate().is_err());
    }
}

#[test]
fn a_run_from_before_working_copies_is_still_there_after_the_upgrade() {
    use blastfurnace_proto::policy::Enforced;
    let (mut s, _, ken, _) = placed();
    let say = |state: &str| Op::RunSandbox {
        run: "r_i".into(),
        sandbox: "iso_i".into(),
        name: "This node".into(),
        local: true,
        state: state.into(),
        ends_at: None,
        skills: vec![],
        left: None,
        enforced: Some(Enforced::new(Level::Process, "sandbox-exec", "none")),
        worktree: None,
    };
    s.host_apply(&ken.ev(S, say("running"))).unwrap();
    // As the version before left it.
    s.conn
        .execute_batch(
            "DROP TABLE docs; DROP TABLE doc_versions; DROP TABLE task_lists; DROP TABLE task_places; DROP TABLE hill_items; DROP TABLE hill_updates; DROP TABLE gauges; DROP TABLE gauge_updates; DROP TABLE boosts; DROP INDEX events_boost_target; ALTER TABLE time_entries DROP COLUMN sent_by; ALTER TABLE time_entries DROP COLUMN day; ALTER TABLE time_entries DROP COLUMN origin; DROP TABLE project_versions; DROP INDEX tasks_version; ALTER TABLE tasks DROP COLUMN version; DROP TABLE anchoring_switches; DROP TABLE signoffs; DROP TABLE signoff_rounds; DROP TABLE signoff_answers; DROP TABLE signoff_policies; DROP TABLE member_keys; DROP TABLE device_trust; ALTER TABLE spaces DROP COLUMN high_security; ALTER TABLE nodes DROP COLUMN terminals; DROP TABLE sprint_schedules; DROP TABLE task_rules; DROP TABLE triage_settings; ALTER TABLE tasks DROP COLUMN triage; ALTER TABLE tasks DROP COLUMN triage_until;
             DROP TABLE task_view_follows; DROP TABLE task_views; DROP TABLE task_links; DROP INDEX tasks_number;
             ALTER TABLE tasks DROP COLUMN number; ALTER TABLE spaces DROP COLUMN task_prefix; ALTER TABLE spaces DROP COLUMN task_next;
             ALTER TABLE run_sandboxes DROP COLUMN worktree;
             UPDATE meta SET v = '21' WHERE k = 'schema';",
        )
        .unwrap();
    crate::schema::migrate(&s.conn).unwrap();
    let w = s.run_work("r_i").unwrap();
    assert!(w.enforced.is_some() && w.worktree.is_none());
    s.host_apply(&ken.ev(S, say("gone"))).unwrap();
}
