// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What the security review of December 2026 found in the engine: ids
//! used again in another space, people who left, guests, and work that
//! grew with the whole log.

use super::*;
use blastfurnace_proto::perms::ModAction;

fn refused(s: &mut Store, ev: Signed, why: &str) {
    let e = s.host_apply(&ev).unwrap_err().to_string();
    assert!(e.contains(why), "{e} (wanted: {why})");
}

fn delete(target: &str) -> Op {
    Op::Delete {
        target: target.into(),
    }
}

fn edit(post: &str, body: &str) -> Op {
    Op::PostEdit {
        post: post.into(),
        title: None,
        body: Some(body.into()),
        card: None,
    }
}

fn edit_comment(comment: &str, body: &str) -> Op {
    Op::CommentEdit {
        comment: comment.into(),
        body: body.into(),
    }
}

fn role(who: &User, role: Role) -> Op {
    Op::MemberSet {
        account: who.id.clone(),
        role,
    }
}

fn run(id: &str, agent: &User, state: RunState) -> Op {
    Op::RunSet {
        run: id.into(),
        post: "p_v".into(),
        request_comment: None,
        agent: agent.id.clone(),
        state,
        steps: vec![],
        summary: None,
        result_comment: None,
        node: None,
    }
}

/// Aiko's space with her post `p_v`, Ken's comment `c_v` on it; Mallory
/// has a space of her own.
fn two_spaces() -> (Store, User, User, User) {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    let mallory = User::new(&s, "mallory");
    space(&mut s, &aiko, "s_team");
    add(&mut s, &aiko, "s_team", &ken);
    space(&mut s, &mallory, "s_m");
    s.host_apply(&aiko.ev("s_team", post("p_v", "Quarterly plan")))
        .unwrap();
    s.host_apply(&ken.ev("s_team", comment("c_v", "p_v", None, "looks good")))
        .unwrap();
    (s, aiko, ken, mallory)
}

fn log_has(s: &Store, words: &str) -> bool {
    s.conn()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE instr(json, ?1) > 0)",
            [words],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn an_id_from_another_space_cannot_be_used_again() {
    let (mut s, _, _, mallory) = two_spaces();
    s.host_apply(&mallory.ev("s_m", post("p_m", "bait")))
        .unwrap();
    // A comment named like someone's post, a post like someone's comment.
    refused(
        &mut s,
        mallory.ev("s_m", comment("p_v", "p_m", None, "x")),
        "already used",
    );
    refused(&mut s, mallory.ev("s_m", post("c_v", "x")), "already used");
    refused(
        &mut s,
        mallory.ev(
            "s_m",
            Op::Branch {
                new_post: "c_v".into(),
                from_post: "p_m".into(),
                from_comment: "p_m".into(),
                title: "x".into(),
                mode: BranchMode::Copy,
            },
        ),
        "already used",
    );
    s.host_apply(&mallory.ev("s_m", delete("p_m"))).unwrap();
    assert!(log_has(&s, "Quarterly plan") && log_has(&s, "looks good"));
}

/// A log from before the check may hold such a pair; deleting one still
/// leaves the other space's words alone.
#[test]
fn a_delete_erases_only_in_its_own_space() {
    let (mut s, aiko, _, mallory) = two_spaces();
    s.host_apply(&mallory.ev("s_m", post("p_m", "bait")))
        .unwrap();
    s.conn()
        .execute(
            "INSERT INTO comments(id, post, path, depth, author, body, kind, created_at, seq)
             VALUES ('p_v', 'p_m', '000001', 0, ?1, 'x', 'comment', 1, 1)",
            [&mallory.id],
        )
        .unwrap();
    s.host_apply(&mallory.ev("s_m", delete("p_m"))).unwrap();
    assert!(log_has(&s, "Quarterly plan"));
    s.host_apply(&aiko.ev("s_team", delete("p_v"))).unwrap();
    assert!(!log_has(&s, "Quarterly plan") && !log_has(&s, "looks good"));
}

#[test]
fn people_who_left_cannot_rewrite_their_words() {
    let (mut s, aiko, ken, _) = two_spaces();
    s.host_apply(&ken.ev("s_team", post("p_k", "Notes")))
        .unwrap();
    s.host_apply(&ken.ev("s_team", edit("p_k", "more notes")))
        .unwrap();
    // Timed out: no edits either.
    let timeout = |action, until| Op::Moderate {
        action,
        account: Some(ken.id.clone()),
        until,
        seconds: None,
        reason: None,
        delete_hours: None,
    };
    let until = blastfurnace_proto::now_ms() + 600_000;
    s.host_apply(&aiko.ev("s_team", timeout(ModAction::Timeout, Some(until))))
        .unwrap();
    refused(&mut s, ken.ev("s_team", edit("p_k", "abuse")), "timed out");
    refused(
        &mut s,
        ken.ev("s_team", edit_comment("c_v", "abuse")),
        "timed out",
    );
    s.host_apply(&aiko.ev("s_team", timeout(ModAction::Untimeout, None)))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_team",
        Op::MemberRemove {
            account: ken.id.clone(),
        },
    ))
    .unwrap();
    for op in [
        edit("p_k", "abuse"),
        edit_comment("c_v", "abuse"),
        delete("p_k"),
        delete("c_v"),
        Op::PostSetState {
            post: "p_k".into(),
            state: PostState::Resolved,
            answer: None,
        },
    ] {
        refused(&mut s, ken.ev("s_team", op), "not a member");
    }
}

#[test]
fn a_moderator_cannot_lift_their_own_timeout() {
    let (mut s, aiko, ken, _) = two_spaces();
    s.host_apply(&aiko.ev(
        "s_team",
        Op::RoleSet {
            role: "mods".into(),
            name: "Mods".into(),
            color: None,
            position: Some(50),
            mentionable: false,
            allow: vec!["moderate.timeout".into()],
            deny: vec![],
            removed: false,
        },
    ))
    .unwrap();
    s.host_apply(&aiko.ev(
        "s_team",
        Op::RoleAssign {
            account: ken.id.clone(),
            role: "mods".into(),
            on: true,
        },
    ))
    .unwrap();
    let op = |action, until| Op::Moderate {
        action,
        account: Some(ken.id.clone()),
        until,
        seconds: None,
        reason: None,
        delete_hours: None,
    };
    let until = blastfurnace_proto::now_ms() + 600_000;
    s.host_apply(&aiko.ev("s_team", op(ModAction::Timeout, Some(until))))
        .unwrap();
    refused(
        &mut s,
        ken.ev("s_team", op(ModAction::Untimeout, None)),
        "below your highest role",
    );
}

#[test]
fn guests_stay_guests_and_start_no_agents() {
    let (mut s, aiko, ken, _) = two_spaces();
    let gina = User::new(&s, "gina");
    let bot = User::new(&s, "bot");
    s.conn()
        .execute("UPDATE spaces SET kind = 'open' WHERE id = 's_team'", [])
        .unwrap();
    s.host_apply(&aiko.ev("s_team", role(&gina, Role::Guest)))
        .unwrap();
    s.host_apply(&aiko.ev("s_team", role(&bot, Role::Agent)))
        .unwrap();
    refused(
        &mut s,
        gina.ev("s_team", run("r_g", &bot, RunState::Queued)),
        "guests can't start agents",
    );
    // But for the one run a member lends them their own AI for.
    s.lend_run("r_lent").unwrap();
    s.host_apply(&gina.ev("s_team", run("r_lent", &bot, RunState::Queued)))
        .unwrap();
    refused(
        &mut s,
        gina.ev("s_team", run("r_lent", &bot, RunState::Queued)),
        "guests can't start agents",
    );
    refused(
        &mut s,
        gina.ev("s_team", run("r_h", &bot, RunState::Queued)),
        "guests can't start agents",
    );
    s.host_apply(&ken.ev("s_team", run("r_k", &bot, RunState::Queued)))
        .unwrap();
    // Leaving and joining again isn't a way up...
    s.host_apply(&gina.ev(
        "s_team",
        Op::MemberRemove {
            account: gina.id.clone(),
        },
    ))
    .unwrap();
    refused(
        &mut s,
        gina.ev("s_team", role(&gina, Role::Member)),
        "you were a guest here",
    );
    // ...but a member who left an open space may come back.
    s.host_apply(&ken.ev(
        "s_team",
        Op::MemberRemove {
            account: ken.id.clone(),
        },
    ))
    .unwrap();
    s.host_apply(&ken.ev("s_team", role(&ken, Role::Member)))
        .unwrap();
}

/// Who may be asked for a secret for a run: who asked for it, or who wrote
/// the message @furnace started it on; never an agent or a workflow.
#[test]
fn a_run_works_for_the_person_whose_message_it_answers() {
    let (mut s, aiko, ken, _) = two_spaces();
    let furnace = User::new(&s, "furnace");
    s.conn()
        .execute("UPDATE accounts SET agent = 1 WHERE id = ?1", [&furnace.id])
        .unwrap();
    let bot = User::new(&s, "bot");
    for who in [&furnace, &bot] {
        s.host_apply(&aiko.ev("s_team", role(who, Role::Agent)))
            .unwrap();
    }
    // Ken asks himself.
    s.host_apply(&ken.ev("s_team", run("r_k", &bot, RunState::Queued)))
        .unwrap();
    assert_eq!(s.run_person("r_k").unwrap(), Some(ken.id.clone()));
    // Automatic routing asks on his comment.
    let mut routed = run("r_routed", &bot, RunState::Queued);
    if let Op::RunSet {
        request_comment, ..
    } = &mut routed
    {
        *request_comment = Some("c_v".into());
    }
    s.host_apply(&furnace.ev("s_team", routed.clone())).unwrap();
    assert_eq!(s.run_person("r_routed").unwrap(), Some(ken.id.clone()));
    // Someone else asking on his comment is asked themselves.
    if let Op::RunSet { run, .. } = &mut routed {
        *run = "r_aiko".into();
    }
    s.host_apply(&aiko.ev("s_team", routed)).unwrap();
    assert_eq!(s.run_person("r_aiko").unwrap(), Some(aiko.id.clone()));
    // Once he left the space, nobody is asked.
    s.host_apply(&ken.ev(
        "s_team",
        Op::MemberRemove {
            account: ken.id.clone(),
        },
    ))
    .unwrap();
    assert_eq!(s.run_person("r_k").unwrap(), None);
    assert_eq!(s.run_person("r_routed").unwrap(), None);
    assert_eq!(s.run_person("r_none").unwrap(), None);
}

#[test]
fn a_space_keeps_an_owner() {
    let (mut s, aiko, ken, _) = two_spaces();
    refused(
        &mut s,
        aiko.ev("s_team", role(&aiko, Role::Member)),
        "needs an owner",
    );
    s.host_apply(&aiko.ev("s_team", role(&ken, Role::Owner)))
        .unwrap();
    s.host_apply(&aiko.ev("s_team", role(&aiko, Role::Member)))
        .unwrap();
}

#[test]
fn moving_a_branch_elsewhere_needs_someone_who_manages_posts() {
    let (mut s, aiko, ken, _) = two_spaces();
    s.host_apply(&aiko.ev("s_team", comment("c_a", "p_v", Some("c_v"), "agreed")))
        .unwrap();
    space(&mut s, &ken, "s_k");
    let branch = |id: &str, mode| Op::Branch {
        new_post: id.into(),
        from_post: "p_v".into(),
        from_comment: "c_v".into(),
        title: "Mine".into(),
        mode,
    };
    refused(
        &mut s,
        ken.ev("s_k", branch("p_1", BranchMode::Move)),
        "copy it instead",
    );
    s.host_apply(&ken.ev("s_k", branch("p_2", BranchMode::Copy)))
        .unwrap();
    s.host_apply(&ken.ev("s_team", branch("p_3", BranchMode::Move)))
        .unwrap();
}

#[test]
fn mentions_replies_and_branches_have_limits() {
    let (mut s, aiko, _, _) = two_spaces();
    let many = |n: usize| (0..n).map(|i| format!("@u{i} ")).collect::<String>();
    s.host_apply(&aiko.ev("s_team", comment("c_ok", "p_v", None, &many(100))))
        .unwrap();
    for op in [
        comment("c_no", "p_v", None, &many(101)),
        edit("p_v", &many(101)),
        edit_comment("c_ok", &many(101)),
    ] {
        refused(&mut s, aiko.ev("s_team", op), "at most 100 people");
    }
    // Quadratic before: this took seconds.
    let t = std::time::Instant::now();
    assert_eq!(text::mentions(&many(40_000)).len(), 40_000);
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());

    let mut parent: Option<String> = None;
    for i in 0..100 {
        let id = format!("c_d{i}");
        s.host_apply(&aiko.ev("s_team", comment(&id, "p_v", parent.as_deref(), "deeper")))
            .unwrap();
        parent = Some(id);
    }
    refused(
        &mut s,
        aiko.ev(
            "s_team",
            comment("c_deep", "p_v", parent.as_deref(), "deeper"),
        ),
        "too deep",
    );
}

/// The lookups that read the whole log before use an index.
#[test]
fn lookups_in_the_log_use_an_index() {
    let (s, ..) = two_spaces();
    let plan = |sql: &str| -> String {
        let mut st = s
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let n = st.parameter_count();
        let args = vec!["x"; n];
        let rows: Vec<String> = st
            .query_map(rusqlite::params_from_iter(args), |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.join("\n")
    };
    for (sql, index) in [
        (
            "UPDATE events SET redacted = 1 WHERE kind IN ('post_create', 'post_edit') AND json_extract(json, '$.event.op.post') = ?1 AND space = ?2",
            "events_post",
        ),
        (
            "UPDATE events SET redacted = 1 WHERE kind IN ('comment_create', 'comment_edit') AND json_extract(json, '$.event.op.comment') = ?1 AND space = ?2",
            "events_comment",
        ),
        (
            "UPDATE events SET redacted = 1 WHERE kind = 'attach' AND json_extract(json, '$.event.op.target') = ?1 AND space = ?2",
            "events_attach_target",
        ),
        (
            "SELECT seq FROM events WHERE kind IN ('member_set', 'member_remove') AND kind = 'member_remove' AND json_extract(json, '$.event.op.account') = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            "events_member",
        ),
        (
            "SELECT max(received) FROM events WHERE space = ?1 AND author = ?2 AND kind IN ('post_create', 'comment_create', 'branch')",
            "events_author",
        ),
    ] {
        let p = plan(sql);
        assert!(p.contains(&format!("{index} ")) || p.ends_with(index), "{sql}\n{p}");
    }
    for (space, post, file, index) in [
        (false, false, true, "events_attach_file"),
        (false, true, false, "events_attach_target"),
    ] {
        let p = plan(&crate::attach::live(space, post, file));
        assert!(p.contains(&format!("SEARCH e USING INDEX {index}")), "{p}");
        assert!(p.contains("SEARCH l USING INDEX events_attach_file"), "{p}");
    }
}
