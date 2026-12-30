// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A message that repeats (feature `scheduled.repeat`), as its author signs
//! it.
//!
//! The server never writes for anyone, so a repeating message is signed
//! ahead: the author's device signs each message for up to [`HORIZON`] (at
//! most [`MAX_AHEAD`] of them), and any of their devices signs more when it
//! next syncs. What it signs then comes from the [`Series`], which the first
//! device signed too, so a server can't have a device sign words or times
//! its owner didn't choose.

use crate::fillin::Fill;
use crate::repeat::Repeat;
use crate::{b64, canonical, unb64, Card, CommentKind, DeviceKey, Op, PostType, PublicDeviceKey};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

const CTX: &[u8] = b"blastfurnace-message-series-v1";

/// How far ahead a repeating message is signed (ms): two birthdays.
pub const HORIZON: i64 = 2 * 366 * 86_400_000;
/// The most messages of one series that may wait: half a year of a daily
/// one. Each carries a signature of several kilobytes.
pub const MAX_AHEAD: usize = 190;
/// How long a series goes on after it was last signed (ms): ten years.
pub const MAX_RUN: i64 = 3653 * 86_400_000;

/// What a series writes each time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    Post {
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        post_type: PostType,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<Card>,
    },
    Comment {
        post: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        body: String,
    },
}

impl Message {
    /// The words that may have fill-in words: title and body.
    pub fn texts_mut(&mut self) -> Vec<&mut String> {
        match self {
            Message::Post { title, body, .. } => vec![title, body],
            Message::Comment { body, .. } => vec![body],
        }
    }

    /// The op that writes it as `id`.
    pub fn op(&self, id: String) -> Op {
        match self.clone() {
            Message::Post {
                title,
                body,
                post_type,
                card,
            } => Op::PostCreate {
                post: id,
                title,
                body,
                post_type,
                no_bump: false,
                card,
            },
            Message::Comment { post, parent, body } => Op::CommentCreate {
                comment: id,
                post,
                parent,
                body,
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: None,
            },
        }
    }
}

/// A repeating message as a device of its author signed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Series {
    pub v: u32,
    /// `sr_` and 24 hex digits. A changed series keeps it, with a later `at`.
    pub id: String,
    pub account: String,
    /// The device that signed it.
    pub device: String,
    pub space: String,
    pub message: Message,
    pub repeat: Repeat,
    /// Fill-in words in the message, such as `{{month}}`. Left out, the
    /// message is written as it stands, braces and all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Fill>,
    /// When it was signed (ms).
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

impl Series {
    fn unsigned(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("serialises");
        v["sig"] = json!("");
        canonical::to_vec(&v)
    }

    /// Signs it as `device`, whatever it said before.
    pub fn sign(mut self, device: &DeviceKey) -> Series {
        self.v = 1;
        self.device = device.public().id();
        self.sig = b64(&device.sign(CTX, &self.unsigned()));
        self
    }

    /// Its form alone, without the signature.
    pub fn check(&self) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown series version");
        ensure!(
            self.id.len() == 27
                && self.id.starts_with("sr_")
                && self.id[3..].bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid: a series' id is sr_ and 24 hex digits"
        );
        self.repeat.check()?;
        if let Some(f) = &self.fill {
            for t in self.message.clone().texts_mut() {
                f.check(t)?;
            }
        }
        self.op_at(self.at).validate()
    }

    /// Its form, and that `device` signed exactly this.
    pub fn verify(&self, device: &PublicDeviceKey) -> Result<()> {
        self.check()?;
        ensure!(
            self.device == device.id(),
            "forbidden: this series names another device"
        );
        device
            .verify(CTX, &self.unsigned(), &unb64(&self.sig)?)
            .context("forbidden: this series isn't signed by that device")
    }

    /// The message of time `ts`, its fill-in words written for the day it
    /// is planned for, however late it goes out. Its id comes from the
    /// series and the time, so two devices that sign the same one make one
    /// message, not two.
    pub fn op_at(&self, ts: i64) -> Op {
        let h = Sha256::digest(format!("blastfurnace-message-series-v1:{}:{ts}", self.id));
        let prefix = match self.message {
            Message::Post { .. } => "p",
            Message::Comment { .. } => "c",
        };
        let mut message = self.message.clone();
        if let Some(f) = &self.fill {
            for t in message.texts_mut() {
                *t = f.write(t, &self.repeat, ts);
            }
        }
        message.op(format!("{prefix}_{}", hex::encode(&h[..12])))
    }

    /// Its times after `after` and up to `to` (ms), at most `max`, within
    /// [`MAX_RUN`].
    pub fn times(&self, after: i64, to: i64, max: usize) -> Result<Vec<i64>> {
        self.repeat.times(after, to.min(self.runs_until()), max)
    }

    pub fn next(&self, after: i64) -> Result<Option<i64>> {
        Ok(self.times(after, i64::MAX, 1)?.first().copied())
    }

    /// Until when it goes on without being renewed (signed again).
    pub fn runs_until(&self) -> i64 {
        self.at + MAX_RUN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_is_what_its_device_signed() {
        let (key, other) = (DeviceKey::generate(), DeviceKey::generate());
        let s = Series {
            v: 1,
            id: crate::new_id("sr"),
            account: "a_1".into(),
            device: String::new(),
            space: "s_1".into(),
            message: Message::Post {
                title: "Standup".into(),
                body: String::new(),
                post_type: PostType::default(),
                card: None,
            },
            repeat: serde_json::from_value(json!({"every": "day", "time": "09:00", "time_zone": "Asia/Tokyo", "from": "2026-12-30"})).unwrap(),
            fill: None,
            at: 1,
            sig: String::new(),
        }
        .sign(&key);
        s.verify(&key.public()).unwrap();
        assert!(s.verify(&other.public()).is_err());
        let mut t = s.clone();
        t.repeat.time = "10:00".into();
        assert!(t.verify(&key.public()).is_err());
        let mut t = s.clone();
        t.message = Message::Post {
            title: "Other".into(),
            body: String::new(),
            post_type: PostType::default(),
            card: None,
        };
        assert!(t.verify(&key.public()).is_err());
        assert_eq!(s.op_at(5), s.op_at(5));
        assert_ne!(s.op_at(5), s.op_at(6));
        // Fill-in words follow the planned day.
        let mut t = s.clone();
        t.fill = Some(Fill {
            language: "en".into(),
            due_day: None,
        });
        t.message = Message::Comment {
            post: "p_1".into(),
            parent: None,
            body: "{{weekday}}, {{date}}: no {{occurrence}}".into(),
        };
        let ts = crate::time::parse_rfc3339("2027-01-01T09:00:00+09:00").unwrap();
        let Op::CommentCreate { body, .. } = t.op_at(ts) else {
            panic!()
        };
        assert_eq!(body, "Friday, January 1, 2027: no 3");
    }
}
