// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Roles, moderation and polls in the engine: what the host refuses, and
//! that a replica given the host's log refuses the same events.

use super::*;
use blastfurnace_proto::perms::{ModAction, PollResults};

fn set_role(s: &mut Store, by: &User, sp: &str, who: &User, role: Role) -> Result<Applied> {
    s.host_apply(&by.ev(
        sp,
        Op::MemberSet {
            account: who.id.clone(),
            role,
        },
    ))
}

fn role_op(id: &str, pos: u32, allow: &[&str], deny: &[&str]) -> Op {
    Op::RoleSet {
        role: id.into(),
        name: id.to_uppercase(),
        color: Some("#e67e22".into()),
        position: Some(pos),
        mentionable: true,
        allow: allow.iter().map(|s| s.to_string()).collect(),
        deny: deny.iter().map(|s| s.to_string()).collect(),
        removed: false,
    }
}

fn assign(who: &User, role: &str, on: bool) -> Op {
    Op::RoleAssign {
        account: who.id.clone(),
        role: role.into(),
        on,
    }
}

fn moderate(action: ModAction, who: Option<&User>, until: Option<i64>) -> Op {
    Op::Moderate {
        action,
        account: who.map(|u| u.id.clone()),
        until,
        seconds: None,
        reason: Some("testing".into()),
        delete_hours: None,
    }
}

/// Copies the host's log into a fresh replica, then offers it `extra`
/// (an event the host never took) as the next entry.
fn replica_with(host: &Store, viewer: &User, extra: Signed) -> Result<()> {
    let mut r = replica_of(host);
    let log = host.events_for(&viewer.id, 0, 10_000).unwrap();
    let next = log.last().map(|e| e.seq).unwrap_or(0) + 1;
    for e in &log {
        r.replica_apply(e).unwrap();
    }
    r.replica_apply(&LogEntry {
        seq: next,
        event: extra,
        redacted: false,
        redaction: None,
    })
    .map(|_| ())
}

#[test]
fn custom_roles_grant_and_deny_on_host_and_replica() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let gina = User::new(&s, "gina");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_c");
    set_role(&mut s, &aiko, "s_c", &gina, Role::Guest).unwrap();
    add(&mut s, &aiko, "s_c", &ken);

    // Built-in roles as before: a guest can't post but can comment.
    assert!(s
        .host_apply(&gina.ev("s_c", post("p_g0", "hi")))
        .unwrap_err()
        .to_string()
        .starts_with("forbidden:"));
    s.host_apply(&ken.ev("s_c", post("p_k", "Welcome")))
        .unwrap();
    s.host_apply(&gina.ev("s_c", comment("c_g", "p_k", None, "thanks")))
        .unwrap();
    assert!(!s.can(&gina.id, "s_c", "post.create").unwrap());
    assert!(s.can(&ken.id, "s_c", "post.create").unwrap());
    assert!(s.can(&aiko.id, "s_c", "voice.screen").unwrap());
    assert!(!s.can(&gina.id, "s_c", "no.such").unwrap());

    // A role that lets guests post, and one that keeps Ken quiet.
    s.host_apply(&aiko.ev("s_c", role_op("speakers", 5, &["post.create"], &[])))
        .unwrap();
    s.host_apply(&aiko.ev("s_c", role_op("muted", 6, &[], &["post.create", "react"])))
        .unwrap();
    s.host_apply(&aiko.ev("s_c", assign(&gina, "speakers", true)))
        .unwrap();
    s.host_apply(&aiko.ev("s_c", assign(&ken, "muted", true)))
        .unwrap();
    assert!(s.can(&gina.id, "s_c", "post.create").unwrap());
    assert!(!s.can(&ken.id, "s_c", "post.create").unwrap());
    s.host_apply(&gina.ev("s_c", post("p_g1", "Now I can")))
        .unwrap();
    let refused = ken.ev("s_c", post("p_k2", "Can I?"));
    assert!(s
        .host_apply(&refused)
        .unwrap_err()
        .to_string()
        .contains("can't post"));
    // A replica holding the space refuses the same event, should a host slip it in.
    let err = replica_with(&s, &aiko, refused).unwrap_err().to_string();
    assert!(err.starts_with("forbidden:"), "{err}");
    // ...and accepts what the host accepted.
    replica_with(&s, &aiko, gina.ev("s_c", post("p_g2", "Again"))).unwrap();

    // An override of the built-in member role: no @everyone.
    s.host_apply(&aiko.ev(
        "s_c",
        Op::RoleSet {
            role: "member".into(),
            name: String::new(),
            color: None,
            position: None,
            mentionable: false,
            allow: vec![],
            deny: vec!["mention.everyone".into()],
            removed: false,
        },
    ))
    .unwrap();
    s.host_apply(&aiko.ev("s_c", assign(&ken, "muted", false)))
        .unwrap();
    let loud = ken.ev("s_c", comment("c_e", "p_k", None, "@everyone look"));
    assert!(s.host_apply(&loud).is_err());
    s.host_apply(&ken.ev("s_c", comment("c_q", "p_k", None, "@aiko look")))
        .unwrap();
    assert_eq!(s.roles("s_c").unwrap().len(), 3);
}

#[test]
fn hierarchy_limits_who_manages_whom() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let mo = User::new(&s, "mo");
    let ken = User::new(&s, "ken");
    let ada = User::new(&s, "ada");
    space(&mut s, &aiko, "s_h");
    add(&mut s, &aiko, "s_h", &mo);
    add(&mut s, &aiko, "s_h", &ken);
    set_role(&mut s, &aiko, "s_h", &ada, Role::Admin).unwrap();
    s.host_apply(&aiko.ev(
        "s_h",
        role_op(
            "mods",
            10,
            &["manage.roles", "moderate.timeout", "moderate.kick"],
            &[],
        ),
    ))
    .unwrap();
    s.host_apply(&aiko.ev("s_h", role_op("helpers", 5, &[], &[])))
        .unwrap();
    s.host_apply(&aiko.ev("s_h", role_op("seniors", 20, &[], &[])))
        .unwrap();
    s.host_apply(&aiko.ev("s_h", assign(&mo, "mods", true)))
        .unwrap();

    // Below: fine. At or above: refused.
    s.host_apply(&mo.ev("s_h", assign(&ken, "helpers", true)))
        .unwrap();
    for op in [
        assign(&ken, "seniors", true),
        assign(&ken, "mods", true),
        role_op("bosses", 15, &[], &[]),
        role_op("helpers", 5, &["moderate.ban"], &[]),
    ] {
        let e = s.host_apply(&mo.ev("s_h", op)).unwrap_err().to_string();
        assert!(e.starts_with("forbidden:"), "{e}");
    }
    // A replica refuses a hierarchy breach the host let through.
    let breach = mo.ev("s_h", assign(&ken, "seniors", true));
    assert!(replica_with(&s, &aiko, breach).is_err());
    // Mo can time out Ken, not Ada (an admin) or Aiko (the owner).
    let soon = now_ms() + 60_000;
    s.host_apply(&mo.ev("s_h", moderate(ModAction::Timeout, Some(&ken), Some(soon))))
        .unwrap();
    for who in [&ada, &aiko] {
        assert!(s
            .host_apply(&mo.ev("s_h", moderate(ModAction::Timeout, Some(who), Some(soon))))
            .is_err());
    }
    // Only an owner overrides admin; an admin can change the member role.
    let admin_override = Op::RoleSet {
        role: "admin".into(),
        name: String::new(),
        color: None,
        position: None,
        mentionable: false,
        allow: vec![],
        deny: vec!["moderate.ban".into()],
        removed: false,
    };
    assert!(s
        .host_apply(&ada.ev("s_h", admin_override.clone()))
        .is_err());
    s.host_apply(&aiko.ev("s_h", admin_override)).unwrap();
    assert!(!s.can(&ada.id, "s_h", "moderate.ban").unwrap());
    assert!(s.can(&aiko.id, "s_h", "moderate.ban").unwrap());
}

#[test]
fn timeouts_bans_and_slow_mode() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_m");
    add(&mut s, &aiko, "s_m", &ken);
    s.host_apply(&ken.ev("s_m", post("p_1", "first"))).unwrap();
    let until = now_ms() + 60_000;
    s.host_apply(&aiko.ev("s_m", moderate(ModAction::Timeout, Some(&ken), Some(until))))
        .unwrap();
    let e = s
        .host_apply(&ken.ev("s_m", comment("c_1", "p_1", None, "hello?")))
        .unwrap_err()
        .to_string();
    assert!(e.contains("timed out"), "{e}");
    assert!(!s.can(&ken.id, "s_m", "voice.speak").unwrap());
    assert!(s.can(&ken.id, "s_m", "voice.connect").unwrap());
    // The clock moves on (can_at takes the time).
    assert!(s
        .can_at(&ken.id, "s_m", "comment.create", until + 1)
        .unwrap());
    s.host_apply(&aiko.ev("s_m", moderate(ModAction::Untimeout, Some(&ken), None)))
        .unwrap();
    s.host_apply(&ken.ev("s_m", comment("c_2", "p_1", None, "back")))
        .unwrap();

    // Slow mode.
    s.host_apply(&aiko.ev(
        "s_m",
        Op::Moderate {
            action: ModAction::SlowMode,
            account: None,
            until: None,
            seconds: Some(30),
            reason: None,
            delete_hours: None,
        },
    ))
    .unwrap();
    // What came before slow mode doesn't count; the next one does.
    s.host_apply(&ken.ev("s_m", comment("c_3a", "p_1", None, "first")))
        .unwrap();
    let e = s
        .host_apply(&ken.ev("s_m", comment("c_3", "p_1", None, "again")))
        .unwrap_err()
        .to_string();
    assert!(e.contains("slow mode"), "{e}");
    s.host_apply(&aiko.ev("s_m", comment("c_4", "p_1", None, "admins aren't slowed")))
        .unwrap();
    s.host_apply(&aiko.ev("s_m", comment("c_5", "p_1", None, "nor twice")))
        .unwrap();

    // Ban: out, can't come back, and the banner may delete their words.
    s.host_apply(&aiko.ev("s_m", moderate(ModAction::Ban, Some(&ken), None)))
        .unwrap();
    s.host_apply(&aiko.ev(
        "s_m",
        Op::MemberRemove {
            account: ken.id.clone(),
        },
    ))
    .unwrap();
    assert!(s
        .host_apply(&aiko.ev(
            "s_m",
            Op::MemberSet {
                account: ken.id.clone(),
                role: Role::Member
            }
        ))
        .unwrap_err()
        .to_string()
        .contains("banned"));
    s.host_apply(&aiko.ev(
        "s_m",
        Op::Delete {
            target: "p_1".into(),
        },
    ))
    .unwrap();
    let log = s.mod_log("s_m", 10).unwrap();
    assert_eq!(
        log.iter().map(|e| e.action.as_str()).collect::<Vec<_>>(),
        ["ban", "slow_mode", "untimeout", "timeout"]
    );
    assert_eq!(log[0].reason.as_deref(), Some("testing"));
    s.host_apply(&aiko.ev("s_m", moderate(ModAction::Unban, Some(&ken), None)))
        .unwrap();
    add(&mut s, &aiko, "s_m", &ken);
}

#[test]
fn polls_vote_once_change_and_close() {
    let mut s = Store::memory().unwrap();
    let aiko = User::new(&s, "aiko");
    let ken = User::new(&s, "ken");
    space(&mut s, &aiko, "s_p");
    add(&mut s, &aiko, "s_p", &ken);
    s.host_apply(&aiko.ev("s_p", post("p_lunch", "Lunch?")))
        .unwrap();
    let poll = |anonymous: bool, closed: bool, id: &str| Op::PollSet {
        poll: id.into(),
        post: "p_lunch".into(),
        question: "Where?".into(),
        options: vec!["Ramen".into(), "Soba".into(), "Curry".into()],
        multi: false,
        anonymous,
        closes_at: None,
        results: PollResults::Always,
        closed,
    };
    // Only the post's author puts a poll on it.
    assert!(s
        .host_apply(&ken.ev("s_p", poll(false, false, "q_1")))
        .is_err());
    s.host_apply(&aiko.ev("s_p", poll(false, false, "q_1")))
        .unwrap();
    let vote = |c: Vec<u8>| Op::PollVote {
        poll: "q_1".into(),
        choices: c,
    };
    s.host_apply(&ken.ev("s_p", vote(vec![0]))).unwrap();
    s.host_apply(&ken.ev("s_p", vote(vec![1]))).unwrap();
    assert!(s.host_apply(&ken.ev("s_p", vote(vec![0, 1]))).is_err());
    assert!(s.host_apply(&ken.ev("s_p", vote(vec![7]))).is_err());
    s.host_apply(&aiko.ev("s_p", vote(vec![1]))).unwrap();
    let p = s.poll(&ken.id, "q_1").unwrap().unwrap();
    assert_eq!(p.tally, vec![0, 2, 0]);
    assert_eq!(p.voters, 2);
    assert_eq!(p.mine, vec![1]);
    assert!(s
        .host_apply(&ken.ev("s_p", poll(false, true, "q_1")))
        .is_err());
    s.host_apply(&aiko.ev("s_p", poll(false, true, "q_1")))
        .unwrap();
    let late = ken.ev("s_p", vote(vec![2]));
    assert!(s
        .host_apply(&late)
        .unwrap_err()
        .to_string()
        .starts_with("closed:"));
    assert!(replica_with(&s, &aiko, late).is_err());
    // Anonymous polls take no signed votes.
    s.host_apply(&aiko.ev("s_p", poll(true, false, "q_2")))
        .unwrap();
    let e = s
        .host_apply(&ken.ev(
            "s_p",
            Op::PollVote {
                poll: "q_2".into(),
                choices: vec![0],
            },
        ))
        .unwrap_err()
        .to_string();
    assert!(e.contains("anonymous"), "{e}");
}
