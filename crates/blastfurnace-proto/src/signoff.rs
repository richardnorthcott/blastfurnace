// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sign-offs (feature `signoffs`): people approve or object to a post as it
//! stands. The shapes, the rules that need no state, and the fingerprint of
//! the text an answer is about. Who may answer and what counts is in the
//! engine (`signoffs.rs`), which every replica runs.

use crate::{canonical, check_id, perms, Role};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The most rules one sign-off has; all of them must be met.
pub const MAX_RULES: usize = 10;
/// The most people one rule names.
pub const MAX_PEOPLE: usize = 500;
/// The most sign-offs a post holds, and saved rules a space holds.
pub const MAX_ON_A_POST: i64 = 20;
pub const MAX_POLICIES: i64 = 100;

/// Who has to sign, and how many of them.
///
/// With `roles` or `everyone`, `people` is who held such a role (or was a
/// member) when it was asked: the host checks it is exactly them, less the
/// agents, whoever asked and whoever wrote the post. With neither, `people`
/// are the ones named, and `group` says which user group they came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// What the app calls it, such as "Legal"; may be empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Built-in roles (`reviewer`, `admin`, …; `admin` takes in owners) or
    /// custom ones: anyone holding one of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Every member who is neither an agent nor a guest.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub everyone: bool,
    /// The user group's handle, without the @.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<String>,
    /// How many of them must approve; left out: all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need: Option<u32>,
}

impl Rule {
    /// How many approvals meet it.
    pub fn needed(&self) -> usize {
        self.need.map_or(self.people.len(), |n| n as usize)
    }

    /// Whether the people are worked out when it is asked.
    pub fn open(&self) -> bool {
        self.everyone || !self.roles.is_empty() || self.group.is_some()
    }

    /// As saved rules hold it: without the people it was worked out to.
    pub fn template(&self) -> Rule {
        let mut r = self.clone();
        if r.open() {
            r.people.clear();
        }
        r
    }
}

/// One person's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Reject,
    /// Takes an earlier answer back.
    Withdraw,
}

/// `template`: saved rules, where only named people are listed.
pub(crate) fn check_rules(rules: &[Rule], template: bool) -> Result<()> {
    ensure!(
        (1..=MAX_RULES).contains(&rules.len()),
        "a sign-off has 1 to {MAX_RULES} rules"
    );
    for r in rules {
        ensure!(
            r.label.chars().count() <= 80,
            "a rule's name is up to 80 characters"
        );
        let kinds = [r.everyone, !r.roles.is_empty(), r.group.is_some()]
            .iter()
            .filter(|x| **x)
            .count();
        ensure!(
            kinds <= 1,
            "a rule asks for roles, everyone, a group or named people: one of them"
        );
        ensure!(r.roles.len() <= 10, "a rule names at most 10 roles");
        for (i, role) in r.roles.iter().enumerate() {
            let ok = match perms::builtin(role) {
                Some(b) => b != Role::Agent,
                None => perms::role_id_ok(role),
            };
            ensure!(ok, "agents can't sign off, and {role:?} is no other role");
            ensure!(!r.roles[..i].contains(role), "a role is named twice");
        }
        if let Some(g) = &r.group {
            ensure!(
                !g.is_empty() && g.len() <= 64 && !g.starts_with('@'),
                "a group is its handle, without the @"
            );
        }
        ensure!(
            r.people.len() <= MAX_PEOPLE,
            "a rule covers at most {MAX_PEOPLE} people"
        );
        let mut seen = std::collections::HashSet::new();
        for p in &r.people {
            check_id(p)?;
            ensure!(seen.insert(p), "someone is named twice in a rule");
        }
        if template && r.open() {
            ensure!(
                r.people.is_empty(),
                "saved rules for roles, everyone or a group name nobody"
            );
        } else {
            ensure!(!r.people.is_empty(), "there is nobody who can sign that");
            ensure!(
                r.needed() <= r.people.len(),
                "a rule asks for more approvals than it has people"
            );
        }
        ensure!(r.need != Some(0), "a rule needs at least one approval");
    }
    Ok(())
}

/// The fingerprint an answer is signed with: what is asked, of whom, and
/// the post's words and files as they stand. `files` are (id, SHA-256).
pub fn digest(
    post: &str,
    title: &str,
    body: &str,
    files: &[(String, String)],
    ask: &str,
    rules: &[Rule],
) -> String {
    let mut files = files.to_vec();
    files.sort();
    files.dedup();
    let v = serde_json::json!({
        "ask": ask,
        "body": body,
        "files": files.iter().map(|(id, sha)| serde_json::json!({"id": id, "sha256": sha})).collect::<Vec<_>>(),
        "format": "signoff/1",
        "post": post,
        "rules": rules,
        "title": title,
    });
    hex(&Sha256::digest(canonical::to_vec(&v)))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn check_digest(d: &str) -> Result<()> {
    ensure!(
        d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "an answer names the text it is about by its SHA-256"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(people: &[&str], need: Option<u32>) -> Rule {
        Rule {
            people: people.iter().map(|p| p.to_string()).collect(),
            need,
            ..Default::default()
        }
    }

    #[test]
    fn rules_are_checked() {
        let ok = |r: Rule| check_rules(&[r], false).is_ok();
        assert!(ok(named(&["u_1", "u_2"], None)));
        assert!(ok(named(&["u_1", "u_2"], Some(1))));
        assert!(!ok(named(&["u_1"], Some(2))));
        assert!(!ok(named(&["u_1"], Some(0))));
        assert!(!ok(named(&["u_1", "u_1"], None)));
        assert!(!ok(named(&[], None)));
        assert!(!ok(Rule {
            roles: vec!["agent".into()],
            ..named(&["u_1"], None)
        }));
        assert!(!ok(Rule {
            roles: vec!["admin".into()],
            everyone: true,
            ..named(&["u_1"], None)
        }));
        assert!(check_rules(&[], false).is_err());
        // Saved rules name nobody for a role.
        let r = Rule {
            roles: vec!["reviewer".into(), "admin".into()],
            need: Some(1),
            ..Default::default()
        };
        assert!(check_rules(std::slice::from_ref(&r), true).is_ok());
        assert!(check_rules(std::slice::from_ref(&r), false).is_err());
    }

    #[test]
    fn any_change_to_the_text_changes_the_fingerprint() {
        let rules = [named(&["u_1"], None)];
        let f = |id: &str, sha: &str| (id.to_string(), sha.to_string());
        let d = |t: &str, b: &str, files: &[(String, String)], ask: &str| {
            digest("p_1", t, b, files, ask, &rules)
        };
        let base = d("T", "B", &[f("f_1", "aa"), f("f_2", "bb")], "OK?");
        check_digest(&base).unwrap();
        assert_eq!(
            base,
            d("T", "B", &[f("f_2", "bb"), f("f_1", "aa")], "OK?"),
            "the files' order doesn't matter"
        );
        for other in [
            d("T2", "B", &[f("f_1", "aa"), f("f_2", "bb")], "OK?"),
            d("T", "B2", &[f("f_1", "aa"), f("f_2", "bb")], "OK?"),
            d("T", "B", &[f("f_1", "aa")], "OK?"),
            d("T", "B", &[f("f_1", "aa"), f("f_2", "cc")], "OK?"),
            d("T", "B", &[f("f_1", "aa"), f("f_2", "bb")], "Really?"),
        ] {
            assert_ne!(base, other);
        }
    }
}
