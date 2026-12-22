// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Commissions: who may do what, what a stop holds, that every order of
//! events comes out the same, and the status each state gives.

use super::*;
use serde_json::{json, Value};

const S: &str = "s_c";

/// A space with its owner (Aiko), a reviewer who owns nothing (Rei), two
/// members (Ken, Mai), an agent (Bot) and someone outside (Yuki).
struct Shop {
    s: Store,
    aiko: User,
    ken: User,
    mai: User,
    rei: User,
    bot: User,
    yuki: User,
}

fn flag_agent(s: &Store, u: &User) {
    s.upsert_account(&AccountInfo {
        id: u.id.clone(),
        handle: u.id[2..].into(),
        name: u.id.clone(),
        agent: true,
        avatar: None,
    })
    .unwrap();
}

fn member(s: &mut Store, by: &User, who: &User, role: Role) {
    s.host_apply(&by.ev(
        S,
        Op::MemberSet {
            account: who.id.clone(),
            role,
        },
    ))
    .unwrap();
}

fn shop() -> Shop {
    let mut s = Store::memory().unwrap();
    let u = |s: &Store, h: &str| User::new(s, h);
    let (aiko, ken, mai) = (u(&s, "aiko"), u(&s, "ken"), u(&s, "mai"));
    let (rei, bot, yuki) = (u(&s, "rei"), u(&s, "bot"), u(&s, "yuki"));
    flag_agent(&s, &bot);
    space(&mut s, &aiko, S);
    member(&mut s, &aiko, &ken, Role::Member);
    member(&mut s, &aiko, &mai, Role::Member);
    member(&mut s, &aiko, &rei, Role::Reviewer);
    member(&mut s, &aiko, &bot, Role::Agent);
    s.host_apply(&ken.ev(S, post("p_c", "Ship it"))).unwrap();
    Shop {
        s,
        aiko,
        ken,
        mai,
        rei,
        bot,
        yuki,
    }
}

fn set(id: &str, title: &str) -> Op {
    Op::CommissionSet {
        commission: id.into(),
        title: title.into(),
        brief: String::new(),
        owner: None,
        post: None,
        archived: false,
        stopped: None,
    }
}

fn flag(id: &str, stopped: bool) -> Op {
    let Op::CommissionSet {
        commission, title, ..
    } = set(id, "Ship")
    else {
        unreachable!()
    };
    Op::CommissionSet {
        commission,
        title,
        brief: String::new(),
        owner: None,
        post: None,
        archived: false,
        stopped: Some(stopped),
    }
}

fn join(id: &str, run: &str, on: bool) -> Op {
    Op::CommissionRun {
        commission: id.into(),
        run: run.into(),
        on,
    }
}

fn verdict(id: &str, v: ReviewVerdict) -> Op {
    Op::CommissionReview {
        commission: id.into(),
        verdict: v,
        note: None,
    }
}

impl Shop {
    fn run_op(&self, run: &str, state: RunState, result: Option<&str>) -> Op {
        Op::RunSet {
            run: run.into(),
            post: "p_c".into(),
            request_comment: None,
            agent: self.bot.id.clone(),
            state,
            steps: vec![],
            summary: None,
            result_comment: result.map(Into::into),
            node: None,
        }
    }

    fn go(&mut self, ev: Signed) {
        self.s.host_apply(&ev).unwrap();
    }

    fn no(&mut self, ev: Signed) -> String {
        self.s.host_apply(&ev).unwrap_err().to_string()
    }

    /// A finished run of Ken's, with a result waiting for review.
    fn finish(&mut self, run: &str) {
        let c = format!("c_{run}");
        let ev = self.bot.ev(S, comment(&c, "p_c", None, "Done"));
        self.go(ev);
        let ev = self.bot.ev(S, self.run_op(run, RunState::Running, None));
        self.go(ev);
        let ev = self.bot.ev(S, self.run_op(run, RunState::Done, Some(&c)));
        self.go(ev);
    }

    fn view(&self, who: &User, id: &str) -> Commission {
        self.s
            .commissions(&who.id, None, Some(id), true, None)
            .unwrap()
            .pop()
            .unwrap()
    }

    fn status(&self, id: &str) -> String {
        self.view(&self.ken, id).status
    }
}

#[test]
fn who_may_do_what() {
    let mut t = shop();
    // Members make them; agents and people outside don't.
    let ev = t.bot.ev(S, set("cm_b", "Mine"));
    assert!(t.no(ev).starts_with("forbidden: only a person"));
    let ev = t.yuki.ev(S, set("cm_y", "Mine"));
    assert!(t.no(ev).starts_with("forbidden"));
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    // Ken made it; Mai didn't; a reviewer has no special say; an admin has.
    for (who, can) in [(&t.mai, false), (&t.rei, false), (&t.bot, false)] {
        let e = t.s.host_apply(&who.ev(S, set("cm_1", "Other"))).is_ok();
        assert_eq!(e, can, "{}", who.id);
    }
    assert!(t.s.host_apply(&t.mai.ev(S, flag("cm_1", true))).is_err());
    let ev = t.aiko.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    // An owner is a person in the space; a post is in the space.
    let with = |owner: Option<&User>, post: Option<&str>| Op::CommissionSet {
        commission: "cm_1".into(),
        title: "Ship".into(),
        brief: "b".into(),
        owner: owner.map(|o| o.id.clone()),
        post: post.map(Into::into),
        archived: false,
        stopped: None,
    };
    for bad in [
        with(Some(&t.bot), None),
        with(Some(&t.yuki), None),
        with(None, Some("p_none")),
    ] {
        assert!(t.s.host_apply(&t.ken.ev(S, bad)).is_err());
    }
    let op = with(Some(&t.mai), Some("p_c"));
    let ev = t.ken.ev(S, op);
    t.go(ev);
    let v = t.view(&t.mai, "cm_1");
    assert!(v.can_manage && v.can_review);
    assert_eq!(v.owner.unwrap().id, t.mai.id);
    // Ken still manages what he made, and no longer reviews it.
    let v = t.view(&t.ken, "cm_1");
    assert!(v.can_manage && !v.can_review);
    assert!(!t.view(&t.bot, "cm_1").can_manage);

    // Runs: who asked, or an admin; never an agent, even for its own run.
    let ev = t.ken.ev(S, t.run_op("r_1", RunState::Queued, None));
    t.go(ev);
    let ev = t.bot.ev(S, t.run_op("r_b", RunState::Queued, None));
    t.go(ev);
    let ev = t.mai.ev(S, join("cm_1", "r_1", true));
    assert!(t.no(ev).starts_with("forbidden: only who asked"));
    let ev = t.bot.ev(S, join("cm_1", "r_b", true));
    assert!(t.no(ev).starts_with("forbidden: an agent"));
    let ev = t.ken.ev(S, join("cm_1", "r_1", true));
    t.go(ev);
    let ev = t.aiko.ev(S, join("cm_1", "r_b", true));
    t.go(ev);
    assert_eq!(t.view(&t.ken, "cm_1").runs.len(), 2);

    // Review: the owner or an admin, once nothing is under way.
    let ev = t.mai.ev(S, verdict("cm_1", ReviewVerdict::Accepted));
    assert!(t.no(ev).contains("aren't finished"));
    t.finish("r_1");
    t.finish("r_b");
    for who in [&t.ken, &t.rei, &t.bot, &t.yuki] {
        let ev = who.ev(S, verdict("cm_1", ReviewVerdict::Accepted));
        let e = t.s.host_apply(&ev).unwrap_err().to_string();
        assert!(e.starts_with("forbidden"), "{}: {e}", who.id);
    }
    let ev = t.mai.ev(S, verdict("cm_1", ReviewVerdict::Accepted));
    t.go(ev);
    // Mai leaves: it falls back to Ken, who made it.
    let ev = t.aiko.ev(
        S,
        Op::MemberRemove {
            account: t.mai.id.clone(),
        },
    );
    t.go(ev);
    let v = t.view(&t.ken, "cm_1");
    assert_eq!(v.owner.as_ref().unwrap().id, t.ken.id);
    assert!(v.can_review);
    // And an op naming her is refused, but the plan leaves her out.
    let plan =
        t.s.plan_commission(&t.ken.id, &json!({"commission": "cm_1", "title": "New"}))
            .unwrap();
    let ev = t.ken.ev(S, plan.ops[0].clone());
    t.go(ev);
    assert_eq!(t.view(&t.ken, "cm_1").title, "New");
    assert_eq!(t.view(&t.ken, "cm_1").brief, "b");
}

#[test]
fn an_agent_never_reviews_even_if_the_host_says_so() {
    let mut t = shop();
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    let mut replica = replica_of(&t.s);
    for e in t.s.events_for(&t.aiko.id, 0, 1000).unwrap() {
        replica.replica_apply(&e).unwrap();
    }
    let mut entry = t.s.events_for(&t.aiko.id, 0, 1000).unwrap().pop().unwrap();
    entry.seq += 1;
    entry.event = t.bot.ev(S, verdict("cm_1", ReviewVerdict::Accepted));
    let e = replica.replica_apply(&entry).unwrap_err().to_string();
    assert!(e.contains("an agent can't review"), "{e}");
}

#[test]
fn only_the_integration_account_among_agents() {
    let mut t = shop();
    t.s.meta_set(INTEGRATION_KEY, &t.bot.id).unwrap();
    let ev = t.bot.ev(S, set("cm_g", "Group"));
    t.go(ev);
    let ev = t.bot.ev(S, set("cm_g", "Renamed"));
    t.go(ev);
    let ev = t.bot.ev(S, join("cm_g", "r_m", true));
    t.go(ev);
    let ev = t.bot.ev(S, t.run_op("r_m", RunState::Running, None));
    t.go(ev);
    assert_eq!(t.status("cm_g"), "running");
    // Its own only, and it never stops, starts again or reviews.
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    for op in [
        set("cm_1", "Mine now"),
        flag("cm_g", true),
        flag("cm_g", false),
        join("cm_1", "r_m", true),
        verdict("cm_g", ReviewVerdict::Accepted),
    ] {
        let ev = t.bot.ev(S, op);
        assert!(t.no(ev).starts_with("forbidden"));
    }
}

#[test]
fn a_stop_holds_every_queued_run() {
    let mut t = shop();
    let node = t.bot.key.public().id();
    let ev = t.bot.ev(
        S,
        Op::NodeSet {
            name: "Mac".into(),
            runners: vec![],
            accepting: true,
            isolation: vec![],
            terminals: None,
        },
    );
    t.go(ev);
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    let place = |t: &Shop, run: &str| {
        let mut op = t.run_op(run, RunState::Queued, None);
        if let Op::RunSet { node: n, .. } = &mut op {
            *n = Some(node.clone());
        }
        op
    };
    let ev = t.ken.ev(S, join("cm_1", "r_1", true));
    t.go(ev);
    let ev = t.ken.ev(S, place(&t, "r_1"));
    t.go(ev);
    // Mai's run is under way in it when Ken stops it: it goes on.
    let ev = t.mai.ev(S, join("cm_1", "r_2", true));
    t.go(ev);
    let ev = t.mai.ev(S, place(&t, "r_2"));
    t.go(ev);
    let ev = t.bot.ev(S, t.run_op("r_2", RunState::Running, None));
    t.go(ev);
    let ev = t.ken.ev(S, flag("cm_1", true));
    t.go(ev);
    assert_eq!(t.status("cm_1"), "stopped");
    let on = t.s.runs_on_node(&node).unwrap();
    let state = |r: &str| on.iter().find(|x| x.id == r).unwrap();
    assert!(state("r_1").held && state("r_1").state == "paused");
    assert!(!state("r_2").held && state("r_2").state == "running");
    // The node was starting it just then, or was away and comes back.
    for st in [RunState::Running, RunState::Done, RunState::NeedsApproval] {
        let ev = t.bot.ev(S, t.run_op("r_1", st, None));
        assert!(t.no(ev).contains("commission is stopped"));
    }
    let ev = t.bot.ev(S, t.run_op("r_2", RunState::Running, None));
    t.go(ev);
    // One placed while it was being stopped is held too.
    let ev = t.ken.ev(S, join("cm_1", "r_3", true));
    t.go(ev);
    let ev = t.ken.ev(S, t.run_op("r_3", RunState::Queued, None));
    t.go(ev);
    let ev = t.bot.ev(S, t.run_op("r_3", RunState::Running, None));
    assert!(t.no(ev).contains("commission is stopped"));
    // So is one made already running.
    let ev = t.ken.ev(S, join("cm_1", "r_4", true));
    t.go(ev);
    let ev = t.ken.ev(S, t.run_op("r_4", RunState::Running, None));
    assert!(t.no(ev).contains("commission is stopped"));
    // Retrying or resuming one by one says why not.
    let e =
        t.s.plan_run_control(&t.ken.id, "r_3", "stop", None)
            .unwrap();
    let ev = t.ken.ev(S, e.ops[0].clone());
    t.go(ev);
    let e =
        t.s.plan_run_control(&t.ken.id, "r_3", "retry", None)
            .unwrap_err();
    assert!(e.to_string().contains("commission is stopped"), "{e}");
    // An edit keeps it stopped; taking a run out lets that one start.
    let ev = t.ken.ev(S, set("cm_1", "Ship soon"));
    t.go(ev);
    assert_eq!(t.status("cm_1"), "stopped");
    let ev = t.ken.ev(S, join("cm_1", "r_1", false));
    t.go(ev);
    let ev = t.bot.ev(S, t.run_op("r_1", RunState::Running, None));
    t.go(ev);
    let ev = t.ken.ev(S, flag("cm_1", false));
    t.go(ev);
    assert_eq!(t.status("cm_1"), "running");
}

#[test]
fn an_admins_stop_is_an_admins_to_undo() {
    let mut t = shop();
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    let ev = t.aiko.ev(S, flag("cm_1", true));
    t.go(ev);
    // Ken made it, but can't start it, nor take the stop over.
    for stop in [true, false] {
        let ev = t.ken.ev(S, flag("cm_1", stop));
        assert!(t.no(ev).contains("space admin"));
    }
    assert!(!t.view(&t.ken, "cm_1").stopped.unwrap().can_resume);
    let e =
        t.s.plan_agent_start(
            &t.ken.id,
            S,
            "Go",
            &["bot".into()],
            None,
            None,
            None,
            Some("cm_1"),
        )
        .unwrap_err();
    assert!(e.to_string().starts_with("forbidden"), "{e}");
    let ev = t.aiko.ev(S, flag("cm_1", false));
    t.go(ev);
    // Ken's own stop is his (or an admin's) to undo.
    let ev = t.ken.ev(S, flag("cm_1", true));
    t.go(ev);
    let plan =
        t.s.plan_agent_start(
            &t.ken.id,
            S,
            "Go",
            &["bot".into()],
            None,
            None,
            None,
            Some("cm_1"),
        )
        .unwrap();
    assert!(matches!(
        plan.ops[0],
        Op::CommissionSet {
            stopped: Some(false),
            ..
        }
    ));
    // The run is put in before it's made.
    let n = plan.ops.len();
    assert!(matches!(plan.ops[n - 2], Op::CommissionRun { .. }));
    assert!(matches!(plan.ops[n - 1], Op::RunSet { .. }));
}

#[test]
fn statuses_in_order() {
    let mut t = shop();
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    assert_eq!(t.status("cm_1"), "empty");
    for r in ["r_1", "r_2"] {
        let ev = t.ken.ev(S, join("cm_1", r, true));
        t.go(ev);
        let ev = t.ken.ev(S, t.run_op(r, RunState::Queued, None));
        t.go(ev);
    }
    let put = |t: &mut Shop, r: &str, st: RunState| {
        let ev = t.ken.ev(S, t.run_op(r, st, None));
        t.go(ev);
    };
    assert_eq!(t.status("cm_1"), "queued");
    put(&mut t, "r_1", RunState::Paused);
    assert_eq!(t.status("cm_1"), "queued", "one can still start");
    put(&mut t, "r_2", RunState::Paused);
    assert_eq!(t.status("cm_1"), "paused");
    put(&mut t, "r_2", RunState::Queued);
    put(&mut t, "r_2", RunState::Running);
    assert_eq!(t.status("cm_1"), "running");
    put(&mut t, "r_2", RunState::NeedsApproval);
    assert_eq!(t.status("cm_1"), "waiting");
    put(&mut t, "r_2", RunState::Failed);
    put(&mut t, "r_1", RunState::Stopped);
    assert_eq!(t.status("cm_1"), "failed");
    put(&mut t, "r_2", RunState::Stopped);
    assert_eq!(t.status("cm_1"), "stopped", "every run was cancelled");
    assert!(t.view(&t.ken, "cm_1").stopped.is_none());
    put(&mut t, "r_2", RunState::Failed);
    // A result beside a failure: review first.
    put(&mut t, "r_1", RunState::Queued);
    t.finish("r_1");
    let v = t.view(&t.ken, "cm_1");
    assert_eq!(v.status, "review");
    assert_eq!(v.review.unwrap().state, "pending");
    assert_eq!((v.counts.review, v.counts.failed), (1, 1));
    // The result accepted on its own: the failure still stands.
    let ev = t.ken.ev(
        S,
        Op::RunReview {
            run: "r_1".into(),
            verdict: ReviewVerdict::Accepted,
            note: None,
            request_comment: None,
            at: None,
            notes: vec![],
        },
    );
    t.go(ev);
    assert_eq!(t.status("cm_1"), "failed");
    // The whole accepted, failure and all.
    let ev = t.ken.ev(S, verdict("cm_1", ReviewVerdict::Accepted));
    t.go(ev);
    let v = t.view(&t.ken, "cm_1");
    assert_eq!(
        (v.status.as_str(), v.review.unwrap().state.as_str()),
        ("done", "accepted")
    );
    // More work after that: it counts anew, and the old word is gone.
    let ev = t.ken.ev(S, join("cm_1", "r_3", true));
    t.go(ev);
    put(&mut t, "r_3", RunState::Queued);
    assert_eq!(t.status("cm_1"), "queued");
    put(&mut t, "r_3", RunState::Failed);
    let v = t.view(&t.ken, "cm_1");
    assert_eq!(v.status, "failed");
    assert!(v.review.is_none());
    // The earlier failure, which was accepted, doesn't count again.
    let ev = t.ken.ev(S, join("cm_1", "r_3", false));
    t.go(ev);
    assert_eq!(t.status("cm_1"), "done");
    // Retried: the same run, still in it.
    put(&mut t, "r_2", RunState::Queued);
    let v = t.view(&t.ken, "cm_1");
    assert_eq!((v.status.as_str(), v.runs.len()), ("queued", 2));
    // Filter by status.
    let list = |st: &str| {
        t.s.commissions(&t.ken.id, Some(S), None, false, Some(st))
            .unwrap()
            .len()
    };
    assert_eq!((list("queued"), list("done")), (1, 0));
    assert!(t
        .s
        .commissions(&t.ken.id, None, None, false, Some("busy"))
        .is_err());
}

#[test]
fn nothing_about_a_run_in_another_space() {
    let mut t = shop();
    space(&mut t.s, &t.yuki, "s_y");
    let ev = t.aiko.ev(
        S,
        Op::MemberSet {
            account: t.yuki.id.clone(),
            role: Role::Member,
        },
    );
    t.go(ev);
    t.s.host_apply(&t.yuki.ev("s_y", post("p_y", "Secret")))
        .unwrap();
    let mut op = t.run_op("r_y", RunState::Running, None);
    if let Op::RunSet { post, agent, .. } = &mut op {
        *post = "p_y".into();
        *agent = t.yuki.id.clone();
    }
    t.s.host_apply(&t.yuki.ev("s_y", op)).unwrap();
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    // Naming it is as naming nothing: no error that tells them apart, and
    // it never shows.
    for (r, who) in [("r_y", &t.ken), ("r_none", &t.ken), ("r_y2", &t.yuki)] {
        let ev = who.ev(S, join("cm_1", r, true));
        t.s.host_apply(&ev).unwrap();
    }
    for r in ["r_y", "r_none"] {
        let e =
            t.s.plan_commission_run(&t.ken.id, "cm_1", &[r.into()], true)
                .unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("not found: no run {r} in this space")
        );
    }
    let v = t.view(&t.ken, "cm_1");
    assert!(v.runs.is_empty() && v.status == "empty");
    assert!(t.s.run("r_y").unwrap().unwrap().commission.is_none());
    // Outside the space there is no such commission.
    let ev = t.aiko.ev(
        S,
        Op::MemberRemove {
            account: t.yuki.id.clone(),
        },
    );
    t.go(ev);
    assert!(t
        .s
        .commissions(&t.yuki.id, None, Some("cm_1"), true, None)
        .unwrap()
        .is_empty());
    for e in [
        t.s.plan_commission(&t.yuki.id, &json!({"commission": "cm_1", "title": "x"})),
        t.s.plan_commission_flag(&t.yuki.id, "cm_1", "stop"),
        t.s.plan_commission_review(&t.yuki.id, "cm_1", "accept", None, None),
    ] {
        assert!(e.unwrap_err().to_string().starts_with("not found"));
    }
    // Its id can't be taken by another space.
    let ev = t.yuki.ev("s_y", set("cm_1", "Mine"));
    assert!(t.s.host_apply(&ev).is_err());
}

#[test]
fn nobody_else_takes_a_run_out_before_it_starts() {
    let mut t = shop();
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    let ev = t.mai.ev(S, set("cm_2", "Other"));
    t.go(ev);
    let ev = t.ken.ev(S, join("cm_1", "r_1", true));
    t.go(ev);
    // Between Ken's two events, Mai can't name his run at all.
    for op in [
        join("cm_1", "r_1", true),
        join("cm_1", "r_1", false),
        join("cm_2", "r_1", true),
    ] {
        let ev = t.mai.ev(S, op);
        assert!(t.no(ev).contains("no such run"));
    }
    // One she named first isn't in hers once it turns out to be Ken's.
    let ev = t.mai.ev(S, join("cm_2", "r_9", true));
    t.go(ev);
    let ev = t.ken.ev(S, t.run_op("r_9", RunState::Queued, None));
    t.go(ev);
    assert!(t.s.run("r_9").unwrap().unwrap().commission.is_none());
}

/// The commission tables and what they come out as, for comparing stores.
fn state(s: &Store, who: &str) -> Value {
    let mut v = serde_json::to_value(s.commissions(who, None, None, true, None).unwrap()).unwrap();
    for c in v.as_array_mut().unwrap() {
        for r in c["runs"].as_array_mut().unwrap() {
            // When each device heard of a run isn't part of it.
            r.as_object_mut().unwrap().remove("checks_summary");
        }
    }
    v
}

#[test]
fn any_order_comes_out_the_same() {
    let mut t = shop();
    let start = t.s.events_for(&t.aiko.id, 0, 1000).unwrap();
    let with = |owner: Option<&str>, title: &str, stopped: Option<bool>| Op::CommissionSet {
        commission: "cm_1".into(),
        title: title.into(),
        brief: String::new(),
        owner: owner.map(Into::into),
        post: Some("p_c".into()),
        archived: false,
        stopped,
    };
    let (k, a) = (
        User {
            id: t.ken.id.clone(),
            key: DeviceKey::from_secret_bytes(&t.ken.key.to_secret_bytes()).unwrap(),
        },
        User {
            id: t.aiko.id.clone(),
            key: DeviceKey::from_secret_bytes(&t.aiko.key.to_secret_bytes()).unwrap(),
        },
    );
    let evs = vec![
        k.ev(S, with(None, "Ship", None)),
        k.ev(S, set("cm_2", "Other")),
        // Before its run; then two people put it in two commissions.
        k.ev(S, join("cm_1", "r_1", true)),
        k.ev(S, t.run_op("r_1", RunState::Failed, None)),
        a.ev(S, join("cm_2", "r_1", true)),
        k.ev(S, join("cm_1", "r_1", true)),
        k.ev(S, join("cm_2", "r_1", false)),
        k.ev(S, t.run_op("r_2", RunState::Failed, None)),
        k.ev(S, join("cm_2", "r_2", true)),
        a.ev(S, join("cm_2", "r_2", false)),
        a.ev(S, with(Some(&t.mai.id), "Ship", Some(true))),
        k.ev(S, with(Some(&t.mai.id), "Ship today", None)),
        a.ev(S, with(Some(&t.mai.id), "Ship it", Some(false))),
        a.ev(S, verdict("cm_1", ReviewVerdict::Accepted)),
    ];
    for e in evs {
        t.go(e);
    }
    let all = t.s.events_for(&t.aiko.id, 0, 1000).unwrap();
    let tail = &all[start.len()..];
    let want = state(&t.s, &t.ken.id);
    assert_eq!(want.as_array().unwrap().len(), 2);
    let one = want
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "cm_1")
        .unwrap();
    assert_eq!(one["title"], "Ship it");
    assert_eq!(one["created_by"]["handle"], "ken");
    assert_eq!(one["status"], "done", "{one}");
    assert_eq!(one["runs"].as_array().unwrap().len(), 1);
    // In order, backwards, and many shuffles (a small fixed generator).
    let mut seed = 7u64;
    for round in 0..60 {
        let mut order: Vec<usize> = (0..tail.len()).collect();
        if round == 1 {
            order.reverse();
        } else if round > 1 {
            for i in (1..order.len()).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                order.swap(i, (seed >> 33) as usize % (i + 1));
            }
        }
        let mut r = replica_of(&t.s);
        for e in &start {
            r.replica_apply(e).unwrap();
        }
        for i in &order {
            r.replica_apply(&tail[*i]).unwrap();
        }
        assert_eq!(state(&r, &t.ken.id), want, "order {order:?}");
    }
    // The home post goes: the commission stays, without it.
    let ev = t.ken.ev(
        S,
        Op::Delete {
            target: "p_c".into(),
        },
    );
    t.go(ev);
    let v = t.view(&t.ken, "cm_1");
    assert!(v.post.is_none() && v.runs.is_empty());
}

#[test]
fn control_never_widens_rights() {
    let mut t = shop();
    let ev = t.ken.ev(S, set("cm_1", "Ship"));
    t.go(ev);
    for (who, r) in [("ken", "r_k"), ("mai", "r_m")] {
        let u = if who == "ken" { &t.ken } else { &t.mai };
        let a = u.ev(S, join("cm_1", r, true));
        let b = u.ev(S, t.run_op(r, RunState::Queued, None));
        let c = u.ev(S, t.run_op(r, RunState::Running, None));
        for e in [a, b, c] {
            t.go(e);
        }
    }
    let plan =
        t.s.plan_commission_control(&t.ken.id, "cm_1", "stop")
            .unwrap();
    assert_eq!(plan.out["changed"], json!(["r_k"]));
    assert_eq!(plan.out["refused"][0]["run"], "r_m");
    assert_eq!(plan.ops.len(), 1);
    let plan =
        t.s.plan_commission_control(&t.aiko.id, "cm_1", "pause")
            .unwrap();
    assert_eq!(plan.ops.len(), 2);
    // Nothing paused: resume has nothing to do, and refuses nothing.
    let plan =
        t.s.plan_commission_control(&t.mai.id, "cm_1", "resume")
            .unwrap();
    assert_eq!(
        (plan.out["changed"].clone(), plan.out["refused"].clone()),
        (json!([]), json!([]))
    );
    for e in [
        t.s.plan_commission_flag(&t.mai.id, "cm_1", "stop"),
        t.s.plan_commission_flag(&t.bot.id, "cm_1", "pause"),
        t.s.plan_commission_control(&t.bot.id, "cm_1", "pause"),
    ] {
        assert!(e.unwrap_err().to_string().starts_with("forbidden"));
    }
}
