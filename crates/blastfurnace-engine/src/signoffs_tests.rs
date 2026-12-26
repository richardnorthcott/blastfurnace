// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sign-offs in the engine: who may answer, what counts, what an edit
//! does, and that a replica works out the same.

use super::*;
use blastfurnace_proto::signoff::{Decision, Rule};
use serde_json::json;
use std::collections::BTreeMap;
use std::rc::Rc;

struct Team {
    s: Store,
    aiko: Rc<User>,
    ken: Rc<User>,
    mai: Rc<User>,
    yuki: Rc<User>,
}

const SP: &str = "s_t";

/// Aiko owns the space; Ken is an Artisan (reviewer), Mai an admin, Yuki a
/// member, and there is an agent. Ken wrote the post.
fn team() -> Team {
    let mut s = Store::memory().unwrap();
    let [aiko, ken, mai, yuki, bot] =
        ["aiko", "ken", "mai", "yuki", "bot"].map(|h| Rc::new(User::new(&s, h)));
    space(&mut s, &aiko, SP);
    for (u, role) in [
        (&ken, Role::Reviewer),
        (&mai, Role::Admin),
        (&yuki, Role::Member),
        (&bot, Role::Agent),
    ] {
        set_role(&mut s, &aiko, u, role);
    }
    s.host_apply(&yuki.ev(SP, post("p_1", "Release notes")))
        .unwrap();
    Team {
        s,
        aiko,
        ken,
        mai,
        yuki,
    }
}

fn set_role(s: &mut Store, by: &User, who: &User, role: Role) {
    s.host_apply(&by.ev(
        SP,
        Op::MemberSet {
            account: who.id.clone(),
            role,
        },
    ))
    .unwrap();
}

impl Team {
    fn ask(&mut self, by: &User, r: serde_json::Value) -> Result<String> {
        let mut r = r;
        if r["signoff"].is_null() {
            r["post"] = json!("p_1");
        }
        let plan = self.s.plan_signoff(&by.id, &r, &BTreeMap::new(), 1_000)?;
        self.s
            .host_apply(&by.ev(&plan.space, plan.ops[0].clone()))?;
        Ok(plan.out["signoff"].as_str().unwrap().into())
    }

    fn get(&self, who: &User, id: &str) -> SignoffInfo {
        let q = SignoffQuery {
            signoff: Some(id.into()),
            ..Default::default()
        };
        self.s.signoffs(&who.id, &q, 1_000).unwrap().pop().unwrap()
    }

    fn answer(&mut self, who: &User, id: &str, d: &str) -> Result<String> {
        let digest = self.get(who, id).digest;
        let r = json!({"signoff": id, "decision": d, "digest": digest, "note": "seen"});
        let plan = self.s.plan_signoff_answer(&who.id, &r, 1_000)?;
        self.s
            .host_apply(&who.ev(&plan.space, plan.ops[0].clone()))?;
        Ok(self.get(who, id).state)
    }

    fn edit(&mut self, by: &User, body: &str) {
        self.s
            .host_apply(&by.ev(
                SP,
                Op::PostEdit {
                    post: "p_1".into(),
                    title: None,
                    body: Some(body.into()),
                    card: None,
                },
            ))
            .unwrap();
    }

    /// A replica of the host's log says the same as the host.
    fn replica_agrees(&self, who: &User, id: &str) {
        let mut r = replica_of(&self.s);
        for e in &self.s.events_for(&who.id, 0, 10_000).unwrap() {
            r.replica_apply(e).unwrap();
        }
        let q = SignoffQuery {
            signoff: Some(id.into()),
            ..Default::default()
        };
        let there = r.signoffs(&who.id, &q, 1_000).unwrap().pop().unwrap();
        assert_eq!(json!(there), json!(self.get(who, id)));
    }
}

fn handles(i: &SignoffInfo, rule: usize) -> Vec<String> {
    let mut v: Vec<String> = i.rules[rule]
        .people
        .iter()
        .map(|p| p.person.handle.clone())
        .collect();
    v.sort();
    v
}

macro_rules! team {
    ($t:ident, $($u:ident),*) => {
        let mut $t = team();
        $(let $u = $t.$u.clone();)*
        let _ = &mut $t;
    };
}

fn refused<T>(r: Result<T>, starts: &str) {
    let e = r.err().expect("refused").to_string();
    assert!(e.starts_with(starts), "{e}");
}

#[test]
fn any_one_artisan_or_master_smith_is_enough() {
    team!(t, aiko, ken, mai, yuki);
    let id = t
        .ask(
            &yuki,
            json!({"ask": "Ship it?", "rules": [{"roles": ["reviewer", "admin"], "need": "any"}]}),
        )
        .unwrap();
    // An owner counts as an admin; the agent and the writer aren't asked.
    assert_eq!(handles(&t.get(&aiko, &id), 0), ["aiko", "ken", "mai"]);
    refused(t.answer(&yuki, &id, "approve"), "forbidden:");
    // One objection doesn't stop the others.
    assert_eq!(t.answer(&ken, &id, "reject").unwrap(), "open");
    assert_eq!(t.answer(&mai, &id, "approve").unwrap(), "approved");
    let i = t.get(&yuki, &id);
    assert_eq!((i.rules[0].approved, i.rules[0].rejected), (1, 1));
    assert!(i.rules[0].met && i.settled_at.is_some());
    // Settled: nothing more to say.
    refused(t.answer(&aiko, &id, "reject"), "closed:");
    t.replica_agrees(&yuki, &id);
}

#[test]
fn the_whole_team_must_agree_and_one_no_ends_it_until_it_is_taken_back() {
    team!(t, aiko, ken, mai, yuki);
    let id = t
        .ask(&aiko, json!({"rules": [{"everyone": true}]}))
        .unwrap();
    // Not whoever asked, nor whoever wrote the post.
    assert_eq!(handles(&t.get(&aiko, &id), 0), ["ken", "mai"]);
    assert_eq!(t.get(&aiko, &id).ask, "Release notes");
    assert_eq!(t.answer(&ken, &id, "approve").unwrap(), "open");
    assert_eq!(t.answer(&mai, &id, "reject").unwrap(), "rejected");
    assert_eq!(t.answer(&mai, &id, "withdraw").unwrap(), "open");
    refused(t.answer(&mai, &id, "withdraw"), "you haven't answered");
    assert_eq!(t.answer(&mai, &id, "approve").unwrap(), "approved");
    t.replica_agrees(&yuki, &id);
}

#[test]
fn a_part_of_the_team_with_a_number_and_several_rules() {
    team!(t, aiko, ken, mai, yuki);
    let id = t
        .ask(
            &aiko,
            json!({"rules": [
                {"label": "Design", "people": ["@ken", "yuki", "mai"], "need": 2},
                {"label": "Lead", "people": ["aiko"]}]}),
        )
        .unwrap();
    assert_eq!(t.answer(&ken, &id, "approve").unwrap(), "open");
    // Named people count, even who wrote it or asked.
    assert_eq!(t.answer(&yuki, &id, "approve").unwrap(), "open");
    let i = t.get(&aiko, &id);
    assert!(i.rules[0].met && !i.rules[1].met && i.can_answer);
    assert_eq!(t.answer(&aiko, &id, "approve").unwrap(), "approved");
    let agent = t.ask(&aiko, json!({"rules": [{"people": ["bot"]}]}));
    refused(agent, "invalid: only people");
    let many = t.ask(&aiko, json!({"rules": [{"people": ["ken"], "need": 2}]}));
    refused(many, "invalid:");
    let _ = mai;
    t.replica_agrees(&yuki, &id);
}

#[test]
fn an_edit_starts_a_new_round_even_after_approval() {
    team!(t, aiko, ken, yuki);
    let id = t
        .ask(&aiko, json!({"rules": [{"people": ["ken"]}]}))
        .unwrap();
    let read = t.get(&ken, &id).digest;
    t.edit(&yuki, "Other words");
    // Ken was looking at the old text.
    let old = json!({"signoff": id, "decision": "approve", "digest": read});
    refused(t.s.plan_signoff_answer(&ken.id, &old, 1_000), "changed:");
    refused(
        t.s.host_apply(&ken.ev(
            SP,
            Op::SignoffAnswer {
                signoff: id.clone(),
                round: 2,
                digest: read,
                decision: Decision::Approve,
                note: String::new(),
            },
        )),
        "changed:",
    );
    assert_eq!(t.answer(&ken, &id, "approve").unwrap(), "approved");
    t.edit(&yuki, "Sneaked in after");
    let i = t.get(&ken, &id);
    assert_eq!((i.state.as_str(), i.round), ("open", 3));
    assert_eq!(i.history[0].state, "approved");
    assert_eq!(i.history[0].answers[0].note, "seen");
    assert_eq!(i.history[1].why, "asked");
    // A file put on the post, or taken off, does the same.
    let attach = |on| Op::Attach {
        target: "p_1".into(),
        file: FileRef {
            id: "f_1".into(),
            name: "plan.pdf".into(),
            mime: "application/pdf".into(),
            size: 10,
            sha256: "0".repeat(64),
            width: None,
            height: None,
        },
        on,
    };
    t.s.host_apply(&yuki.ev(SP, attach(true))).unwrap();
    assert_eq!(t.get(&ken, &id).round, 4);
    t.s.host_apply(&yuki.ev(SP, attach(false))).unwrap();
    assert_eq!(t.get(&ken, &id).round, 5);
    // A comment changes nothing.
    t.s.host_apply(&yuki.ev(SP, comment("c_1", "p_1", None, "Hello")))
        .unwrap();
    assert_eq!(t.get(&ken, &id).round, 5);
    t.replica_agrees(&aiko, &id);
}

#[test]
fn losing_the_role_or_leaving_takes_the_say_away() {
    team!(t, aiko, ken, mai, yuki);
    let id = t
        .ask(&yuki, json!({"rules": [{"roles": ["reviewer"]}]}))
        .unwrap();
    set_role(&mut t.s, &aiko, &ken, Role::Member);
    let i = t.get(&ken, &id);
    assert!(i.stuck && !i.can_answer && i.rules[0].people[0].gone);
    refused(t.answer(&ken, &id, "approve"), "forbidden:");
    // A new Artisan is asked once it is asked again.
    set_role(&mut t.s, &aiko, &mai, Role::Reviewer);
    refused(t.answer(&mai, &id, "approve"), "forbidden:");
    refused(
        t.ask(&ken, json!({"signoff": id, "again": true})),
        "forbidden:",
    );
    t.ask(&yuki, json!({"signoff": id, "again": true})).unwrap();
    let i = t.get(&mai, &id);
    assert_eq!((i.round, i.stuck, i.can_answer), (2, false, true));
    assert_eq!(t.answer(&mai, &id, "approve").unwrap(), "approved");
    t.replica_agrees(&yuki, &id);
}

#[test]
fn a_host_checks_who_a_role_reaches() {
    team!(t, aiko, ken, yuki);
    // Yuki leaves Mai and Aiko out, to need only Ken.
    let op = Op::SignoffSet {
        signoff: "so_x".into(),
        post: "p_1".into(),
        ask: "OK?".into(),
        rules: vec![Rule {
            roles: vec!["reviewer".into(), "admin".into()],
            people: vec![ken.id.clone()],
            ..Default::default()
        }],
        policy: None,
        due_at: None,
        again: false,
        cancelled: false,
    };
    refused(t.s.host_apply(&yuki.ev(SP, op)), "changed:");
    let _ = aiko;
}

#[test]
fn saved_rules_are_followed_to_the_letter() {
    team!(t, aiko, ken, yuki);
    let save = |t: &mut Team, by: &User, r: serde_json::Value| -> Result<String> {
        let plan = t.s.plan_signoff_policy(&by.id, &r)?;
        t.s.host_apply(&by.ev(SP, plan.ops[0].clone()))?;
        Ok(plan.out["policy"].as_str().unwrap().into())
    };
    let rules = json!([{"label": "Checked", "roles": ["reviewer"], "need": "any"}]);
    refused(
        save(
            &mut t,
            &yuki,
            json!({"space": SP, "name": "Release", "rules": rules}),
        ),
        "forbidden:",
    );
    let pol = save(
        &mut t,
        &aiko,
        json!({"space": SP, "name": "Release", "rules": rules, "due_days": 2}),
    )
    .unwrap();
    let id = t.ask(&yuki, json!({"policy": pol})).unwrap();
    let i = t.get(&yuki, &id);
    assert_eq!(i.policy_name.as_deref(), Some("Release"));
    assert_eq!(i.due_at, Some(1_000 + 2 * 86_400_000));
    assert_eq!(handles(&i, 0), ["ken"]);
    // Nobody can claim the saved rules and ask for less.
    let Op::SignoffSet { post, ask, .. } =
        t.s.plan_signoff(
            &yuki.id,
            &json!({"post": "p_1", "rules": [{"people": ["ken", "mai"], "need": 1}]}),
            &BTreeMap::new(),
            1,
        )
        .unwrap()
        .ops
        .remove(0)
    else {
        panic!()
    };
    let cheat = Op::SignoffSet {
        signoff: "so_c".into(),
        post,
        ask,
        rules: vec![Rule {
            people: vec![ken.id.clone()],
            ..Default::default()
        }],
        policy: Some(pol.clone()),
        due_at: None,
        again: false,
        cancelled: false,
    };
    refused(t.s.host_apply(&yuki.ev(SP, cheat)), "changed:");
    // Changing the saved rules leaves what was asked as it was; its date
    // can still move, and it can be called off once they're gone.
    save(
        &mut t,
        &aiko,
        json!({"space": SP, "policy": pol, "rules": [{"everyone": true}]}),
    )
    .unwrap();
    t.ask(&yuki, json!({"signoff": id, "due_at": 5_000}))
        .unwrap();
    assert_eq!(t.get(&yuki, &id).due_at, Some(5_000));
    save(
        &mut t,
        &aiko,
        json!({"space": SP, "policy": pol, "removed": true}),
    )
    .unwrap();
    assert_eq!(t.s.signoff_policies(&yuki.id, SP).unwrap(), json!([]));
    t.ask(&yuki, json!({"signoff": id, "cancel": true}))
        .unwrap();
    assert_eq!(t.get(&yuki, &id).state, "cancelled");
    refused(t.answer(&ken, &id, "approve"), "closed:");
    t.replica_agrees(&yuki, &id);
}

#[test]
fn it_waits_in_needs_you_until_answered() {
    team!(t, aiko, ken, yuki);
    let id = t
        .ask(
            &yuki,
            json!({"ask": "Good?", "rules": [{"people": ["ken"]}]}),
        )
        .unwrap();
    let why = |t: &Team, u: &User| -> Vec<String> {
        t.s.lanes(&u.id)
            .unwrap()
            .needs_you
            .into_iter()
            .flat_map(|i| i.reasons)
            .collect()
    };
    // Reading the post isn't answering.
    t.s.mark_read(&ken.id, "p_1").unwrap();
    assert_eq!(why(&t, &ken), ["YUKI asked for your sign-off"]);
    assert!(why(&t, &aiko).is_empty());
    t.answer(&ken, &id, "approve").unwrap();
    assert!(why(&t, &ken).is_empty());
    assert_eq!(why(&t, &yuki), ["signed off: Good?"]);
    t.s.mark_read(&yuki.id, "p_1").unwrap();
    assert!(why(&t, &yuki).is_empty());
}

/// A device that joins after the post was deleted gets it without its
/// words, so no fingerprint fits; it must still take the log in.
#[test]
fn a_new_replica_takes_a_deleted_posts_sign_off() {
    team!(t, aiko, ken, yuki);
    let id = t
        .ask(&aiko, json!({"rules": [{"people": ["ken"]}]}))
        .unwrap();
    t.edit(&yuki, "Second");
    t.answer(&ken, &id, "approve").unwrap();
    t.s.host_apply(&yuki.ev(
        SP,
        Op::Delete {
            target: "p_1".into(),
        },
    ))
    .unwrap();
    let mut r = replica_of(&t.s);
    for e in &t.s.events_for(&aiko.id, 0, 10_000).unwrap() {
        r.replica_apply(e).unwrap();
    }
    for s in [&t.s, &r] {
        assert!(s
            .signoffs(&aiko.id, &SignoffQuery::default(), 1)
            .unwrap()
            .is_empty());
    }
}
