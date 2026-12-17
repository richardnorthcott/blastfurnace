// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where a reply sits in its thread.
//!
//! Three styles are read:
//! - NIP-10 marked `e` tags: `["e", id, relay, "root"|"reply", pubkey?]`.
//!   A direct reply has only `root`; a nested one `root` and `reply`.
//! - Buzz's style: a direct reply carries only `["e", root, "", "reply"]`;
//!   a nested one `root` and `reply`, as NIP-10.
//! - NIP-10's deprecated positional `e` tags (no markers): one is the
//!   parent and root, several are root first and parent last.
//! - NIP-22 comments (kind 1111): `E` is the root, `e` the parent.
//!
//! Tags marked `mention` are not part of the thread.

use crate::event::Event;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Thread {
    /// The thread's first event, when the reply names it.
    pub root: Option<String>,
    /// The event this one answers.
    pub parent: Option<String>,
}

impl Thread {
    pub fn is_reply(&self) -> bool {
        self.parent.is_some() || self.root.is_some()
    }
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn thread_of(ev: &Event) -> Thread {
    if ev.kind == crate::kind::COMMENT {
        let root = ev
            .values("E")
            .find(|v| hex64(v))
            .map(str::to_ascii_lowercase);
        let parent = ev
            .values("e")
            .find(|v| hex64(v))
            .map(str::to_ascii_lowercase)
            .or_else(|| root.clone());
        return Thread { root, parent };
    }
    let es: Vec<&Vec<String>> = ev.tags_named("e").filter(|t| hex64(&t[1])).collect();
    fn marker(t: &[String]) -> &str {
        t.get(3).map(String::as_str).unwrap_or("")
    }
    let id = |t: &Vec<String>| t[1].to_ascii_lowercase();
    let marked = es.iter().any(|t| !marker(t).is_empty());
    if marked {
        let root = es.iter().find(|t| marker(t) == "root").map(|t| id(t));
        let reply = es.iter().find(|t| marker(t) == "reply").map(|t| id(t));
        return match (root, reply) {
            (Some(r), Some(p)) => Thread {
                root: Some(r),
                parent: Some(p),
            },
            (Some(r), None) => Thread {
                root: Some(r.clone()),
                parent: Some(r),
            },
            // Buzz's direct reply: the target is the root, unless the
            // furnace knows it as a comment (it then nests under it).
            (None, Some(p)) => Thread {
                root: None,
                parent: Some(p),
            },
            (None, None) => Thread::default(),
        };
    }
    match es.len() {
        0 => Thread::default(),
        1 => Thread {
            root: Some(id(es[0])),
            parent: Some(id(es[0])),
        },
        n => Thread {
            root: Some(id(es[0])),
            parent: Some(id(es[n - 1])),
        },
    }
}

/// The thread tags for a reply, as Buzz writes them: a direct reply to the
/// root names it as `reply`; a nested reply names the root as `root` and
/// the parent as `reply`.
pub fn reply_tags(root: &str, parent: &str) -> Vec<Vec<String>> {
    if root == parent {
        vec![vec!["e".into(), root.into(), String::new(), "reply".into()]]
    } else {
        vec![
            vec!["e".into(), root.into(), String::new(), "root".into()],
            vec!["e".into(), parent.into(), String::new(), "reply".into()],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Keys, Unsigned};

    fn ev(kind: u32, tags: &[&[&str]]) -> Event {
        let mut u = Unsigned::new(kind, "x", 1);
        for t in tags {
            u = u.tag(t);
        }
        u.sign(&Keys::generate())
    }

    #[test]
    fn reads_every_style() {
        let (r, p, m) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        // NIP-10 marked, direct and nested.
        let t = thread_of(&ev(1, &[&["e", &r, "", "root"]]));
        assert_eq!(
            (t.root.as_deref(), t.parent.as_deref()),
            (Some(&*r), Some(&*r))
        );
        let t = thread_of(&ev(
            1,
            &[
                &["e", &r, "", "root"],
                &["e", &m, "", "mention"],
                &["e", &p, "", "reply"],
            ],
        ));
        assert_eq!(
            (t.root.as_deref(), t.parent.as_deref()),
            (Some(&*r), Some(&*p))
        );
        // Buzz's direct reply.
        let t = thread_of(&ev(9, &[&["h", "g"], &["e", &r, "", "reply"]]));
        assert_eq!((t.root, t.parent.as_deref()), (None, Some(&*r)));
        // Positional.
        let t = thread_of(&ev(1, &[&["e", &r], &["e", &m], &["e", &p]]));
        assert_eq!(
            (t.root.as_deref(), t.parent.as_deref()),
            (Some(&*r), Some(&*p))
        );
        // NIP-22.
        let t = thread_of(&ev(
            1111,
            &[&["E", &r, "", ""], &["e", &p, "", ""], &["K", "11"]],
        ));
        assert_eq!(
            (t.root.as_deref(), t.parent.as_deref()),
            (Some(&*r), Some(&*p))
        );
        // Not a reply; a malformed id is ignored.
        assert!(!thread_of(&ev(9, &[&["h", "g"], &["e", "nothex"]])).is_reply());
        // What we write reads back the same.
        let mut u = Unsigned::new(45003, "x", 1);
        u.tags = reply_tags(&r, &p);
        let t = thread_of(&u.sign(&Keys::generate()));
        assert_eq!(
            (t.root.as_deref(), t.parent.as_deref()),
            (Some(&*r), Some(&*p))
        );
    }
}
