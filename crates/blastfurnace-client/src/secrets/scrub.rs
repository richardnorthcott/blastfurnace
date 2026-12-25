// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Takes the values given to runs out of whatever leaves this device:
//! signed events, logs, patches. It finds a value as it is, escaped as in
//! JSON or a URL, in base64 or hexadecimal, line by line, and cut off at the end of a
//! text. An agent that rewrites a value some other way gets it past this:
//! it is a net for accidents, not a wall.

use super::kept;
use crate::Client;
use anyhow::{ensure, Result};
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine;
use blastfurnace_proto::Op;
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use zeroize::Zeroizing;

pub(crate) const GONE: &str = "[private value removed]";
/// The least of a value's start that is taken out where a text ends in it.
const HEAD: usize = 8;

/// The ways a value is looked for, longest first.
struct Net(Vec<Zeroizing<String>>);

impl Net {
    fn of(values: &[Zeroizing<String>]) -> Net {
        let mut all: Vec<Zeroizing<String>> = vec![];
        let mut add = |s: String| {
            let s = Zeroizing::new(s);
            if s.chars().count() >= blastfurnace_proto::secrets::MIN_VALUE && !all.contains(&s) {
                all.push(s);
            }
        };
        for v in values {
            let plain = v.trim();
            let mut whole = vec![plain.to_string()];
            // Lines of a key file; not the one that names its kind.
            if plain.contains('\n') {
                whole.extend(
                    plain
                        .lines()
                        .map(str::trim)
                        .filter(|l| l.len() >= 12 && !l.starts_with("-----"))
                        .map(str::to_string),
                );
            }
            for w in whole {
                let quoted = serde_json::to_string(&w).unwrap_or_default();
                add(quoted[1..quoted.len().max(2) - 1].to_string());
                add(w
                    .bytes()
                    .map(|b| match b {
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                            (b as char).to_string()
                        }
                        _ => format!("%{b:02X}"),
                    })
                    .collect());
                add(hex::encode(&w));
                add(hex::encode_upper(&w));
                // Base64 of a text that holds it, wherever it starts there.
                for lead in 0..3usize {
                    let mut b = vec![0u8; lead];
                    b.extend_from_slice(w.as_bytes());
                    let from = (lead * 4).div_ceil(3);
                    let to = b.len() / 3 * 4;
                    for e in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
                        let t = e.encode(&b);
                        if to > from + 8 {
                            add(t[from..to].to_string());
                        }
                    }
                }
                add(w);
            }
        }
        all.sort_by_key(|s| std::cmp::Reverse(s.len()));
        Net(all)
    }

    /// `None` when nothing was found.
    fn clean(&self, text: &str) -> Option<String> {
        let mut out: Option<String> = None;
        for n in &self.0 {
            let t = out.as_deref().unwrap_or(text);
            if t.contains(n.as_str()) {
                out = Some(t.replace(n.as_str(), GONE));
            }
        }
        // A text cut short in the middle of one.
        let t = out.as_deref().unwrap_or(text);
        let end = t
            .trim_end()
            .trim_end_matches("(cut)")
            .trim_end()
            .trim_end_matches('…')
            .trim_end()
            .len();
        let body = &t[..end];
        let hit = self
            .0
            .iter()
            .filter_map(|n| {
                (HEAD..n.len())
                    .rev()
                    .filter(|k| n.is_char_boundary(*k))
                    .find(|k| body.ends_with(&n[..*k]))
            })
            .max();
        if let Some(k) = hit {
            out = Some(format!("{}{GONE}{}", &body[..end - k], &t[end..]));
        }
        out
    }

    fn json(&self, v: &mut Value) -> bool {
        match v {
            Value::String(s) => match self.clean(s) {
                Some(t) => {
                    *s = t;
                    true
                }
                None => false,
            },
            Value::Array(a) => a.iter_mut().fold(false, |hit, x| self.json(x) | hit),
            Value::Object(o) => {
                // A file a run left, in base64: all of it goes.
                let held = o.get("kind").is_some_and(|k| k == "file")
                    && o.get("data")
                        .and_then(Value::as_str)
                        .and_then(|d| blastfurnace_proto::unb64(d).ok())
                        .is_some_and(|b| self.clean(&String::from_utf8_lossy(&b)).is_some());
                if held {
                    o.insert("data".into(), Value::Null);
                    o.insert("note".into(), "held a private value".into());
                }
                o.values_mut().fold(held, |hit, x| self.json(x) | hit)
            }
            _ => false,
        }
    }
}

fn net(c: &Client) -> Option<Net> {
    let mut dirs: Vec<PathBuf> = super::mine(c)
        .unwrap_or_default()
        .values()
        .filter_map(|m| m.path.as_ref()?.parent().map(PathBuf::from))
        .collect();
    dirs.dedup();
    let mut all: Vec<Zeroizing<String>> = {
        let k = kept(c);
        dirs.extend(k.folder.clone());
        k.values.values().flatten().cloned().collect()
    };
    for d in dirs {
        all.extend(super::desk::values(&d));
    }
    (!all.is_empty()).then(|| Net::of(&all))
}

pub(crate) fn scrub(c: &Client, text: &str) -> String {
    net(c)
        .and_then(|n| n.clean(text))
        .unwrap_or_else(|| text.to_string())
}

impl Client {
    /// `text` without the values people gave runs on this device (feature
    /// `agents.secret_requests`).
    pub fn without_secrets(&self, text: &str) -> String {
        scrub(self, text)
    }
}

/// `v` without the values, when it has any.
pub(crate) fn scrubbed(c: &Client, v: &Value) -> Option<Value> {
    let n = net(c)?;
    let mut v = v.clone();
    n.json(&mut v).then_some(v)
}

/// Before an op is signed.
pub(crate) fn scrub_op(c: &Client, op: &mut Op) -> Result<()> {
    if let Some(v) = net(c).and_then(|n| {
        let mut v = serde_json::to_value(&*op).ok()?;
        n.json(&mut v).then_some(v)
    }) {
        *op = serde_json::from_value(v)?;
    }
    Ok(())
}

/// Before a file is uploaded: refused when a value is in it.
pub(crate) fn refuse_file(c: &Client, path: &str) -> Result<()> {
    let Some(n) = net(c) else { return Ok(()) };
    const PIECE: usize = 1 << 20;
    let longest = n.0.first().map_or(0, |x| x.len());
    let mut f = std::fs::File::open(path)?;
    let mut have: Vec<u8> = vec![];
    loop {
        let before = have.len();
        (&mut f).take(PIECE as u64).read_to_end(&mut have)?;
        let last = have.len() == before;
        let found =
            n.0.iter()
                .any(|x| have.windows(x.len()).any(|w| w == x.as_bytes()));
        ensure!(
            !found,
            "secret: this file has a private value in it that was given to a run"
        );
        if last {
            return Ok(());
        }
        // The next piece may finish a value this one started.
        have.drain(..have.len().saturating_sub(longest));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(v: &str) -> Net {
        Net::of(&[Zeroizing::new(v.to_string())])
    }

    #[test]
    fn a_value_is_found_as_it_is_and_in_the_usual_disguises() {
        let v = "k3y/with+\"odd\" ones";
        let n = net(v);
        for t in [
            format!("before {v} after"),
            format!("{{\"a\": {}}}", serde_json::to_string(v).unwrap()),
            "https://x.example/?k=k3y%2Fwith%2B%22odd%22%20ones&b".to_string(),
            format!("dump {}0a", hex::encode(v)),
        ] {
            let out = n.clean(&t).expect(&t);
            assert!(out.contains(GONE) && !out.contains("with"), "{out}");
        }
        for lead in ["", "a", "ab", "user:"] {
            let whole = format!("{lead}{v}!!");
            for e in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
                let t = e.encode(&whole);
                assert!(n.clean(&t).is_some(), "{lead:?} {t}");
            }
        }
        assert!(n.clean("nothing here, k3y").is_none());
    }

    #[test]
    fn a_value_cut_at_the_end_and_the_lines_of_a_key_file_are_found() {
        let n = net("abcdefghijklmnop");
        assert_eq!(
            n.clean("Run with abcdefghijk…").unwrap(),
            format!("Run with {GONE}…")
        );
        assert_eq!(
            n.clean("x abcdefgh\n\n…(cut)").unwrap(),
            format!("x {GONE}\n\n…(cut)")
        );
        assert!(n.clean("the abc").is_none());
        let pem =
            "-----BEGIN KEY-----\nQUJDREVGR0hJSktMTU5P\nUFFSU1RVVldYWVo=\n-----END KEY-----\n";
        let out = net(pem).clean("line 2 is QUJDREVGR0hJSktMTU5P ok").unwrap();
        assert_eq!(out, format!("line 2 is {GONE} ok"));
        assert!(net(pem).clean("-----BEGIN KEY-----\nother").is_none());
    }

    #[test]
    fn it_is_taken_out_of_every_part_of_a_record() {
        let n = net("abcdefghijklmnop");
        let mut v = serde_json::json!({"a": ["x abcdefghijklmnop"], "kind": "run", "n": 1,
            "f": {"kind": "file", "name": "n", "data": blastfurnace_proto::b64(b"k=abcdefghijklmnop")}});
        assert!(n.json(&mut v));
        assert_eq!(v["f"]["data"], Value::Null);
        assert!(!v.to_string().contains("abcdefgh"), "{v}");
        assert!(!n.json(&mut v));
    }
}
