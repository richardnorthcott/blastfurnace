// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Jobs a person writes to themself (feature `machines.jobs`): an ask for an
//! agent, written on one device, that another machine of theirs starts.
//!
//! The device that wrote it signs it, with when and where it may start. The
//! server only keeps it: a machine starts nothing but what a device of its
//! owner signed for that very machine, so the server can hold a job back but
//! can't make one up, change its words or let one through that waits for
//! its owner's look.

use crate::{b64, canonical, unb64, DeviceKey, PublicDeviceKey};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

const CTX: &[u8] = b"blastfurnace-machine-job-v1";

/// How long a `now` job may wait for its machine (ms). After that it's no
/// longer "now", and its owner is asked again.
pub const NOW_TTL: i64 = 2 * 60_000;
/// How long a `wake` job may wait (ms).
pub const WAKE_TTL: i64 = 30 * 86_400_000;
/// How far apart the two devices' clocks may be (ms).
const SKEW: i64 = 5 * 60_000;
pub const MAX_TEXT: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// Starts as soon as its machine is awake.
    Wake,
    /// Starts nowhere until its owner has looked at it again.
    Review,
    /// Starts at once on a machine that is awake.
    Now,
    /// Never starts: words kept for later.
    Note,
}

/// A job as its owner's device signed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub v: u32,
    /// `j_` and 24 hex digits. A changed job keeps it, with a later `at`.
    pub id: String,
    pub account: String,
    /// The device that signed it.
    pub device: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The agent's account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Where its thread goes; left out, the direct message with the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    pub when: When,
    /// The machine that starts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

impl Job {
    fn unsigned(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("serialises");
        v["sig"] = json!("");
        canonical::to_vec(&v)
    }

    /// Signs it as `device`, whatever it said before.
    pub fn sign(mut self, device: &DeviceKey) -> Job {
        self.v = 1;
        self.device = device.public().id();
        self.sig = b64(&device.sign(CTX, &self.unsigned()));
        self
    }

    /// Its form alone, without the signature.
    pub fn check(&self) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown job version");
        ensure!(
            self.id.len() == 26
                && self.id.starts_with("j_")
                && self.id[2..].bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid: a job's id is j_ and 24 hex digits"
        );
        ensure!(!self.text.trim().is_empty(), "invalid: say what to do");
        ensure!(
            self.text.len() <= MAX_TEXT,
            "invalid: a job is {MAX_TEXT} bytes at most"
        );
        ensure!(
            self.title
                .as_ref()
                .is_none_or(|t| !t.trim().is_empty() && t.len() <= 200),
            "invalid: a job's title is 1 to 200 bytes"
        );
        if matches!(self.when, When::Wake | When::Now) {
            ensure!(
                self.machine.is_some(),
                "invalid: say which machine starts it"
            );
            ensure!(self.agent.is_some(), "invalid: say which agent does it");
        }
        Ok(())
    }

    /// Its form, and that `device` signed exactly this.
    pub fn verify(&self, device: &PublicDeviceKey) -> Result<()> {
        self.check()?;
        ensure!(
            self.device == device.id(),
            "forbidden: this job names another device"
        );
        device
            .verify(CTX, &self.unsigned(), &unb64(&self.sig)?)
            .context("forbidden: this job isn't signed by that device")
    }

    /// Whether `machine` may start it now. Doesn't check the signature.
    pub fn may_start(&self, machine: &str, now: i64) -> Result<()> {
        ensure!(
            self.machine.as_deref() == Some(machine),
            "forbidden: this job is for another machine"
        );
        let ttl = match self.when {
            When::Wake => WAKE_TTL,
            When::Now => NOW_TTL + SKEW,
            When::Review | When::Note => {
                anyhow::bail!("forbidden: this job waits for its owner")
            }
        };
        ensure!(
            self.at <= now + SKEW && now - self.at <= ttl,
            "too old: this job waited too long, or the two devices' clocks differ"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(key: &DeviceKey, when: When, at: i64) -> Job {
        Job {
            v: 1,
            id: crate::new_id("j"),
            account: "a_1".into(),
            device: String::new(),
            text: "Fix the kiln timer".into(),
            title: None,
            agent: Some("a_2".into()),
            space: None,
            when,
            machine: Some("d_mac".into()),
            at,
            sig: String::new(),
        }
        .sign(key)
    }

    #[test]
    fn a_job_starts_only_as_it_was_signed() {
        let (key, other) = (DeviceKey::generate(), DeviceKey::generate());
        let now = 1_800_000_000_000;
        let j = job(&key, When::Wake, now);
        j.verify(&key.public()).unwrap();
        assert!(j.verify(&other.public()).is_err());
        // Nobody on the way changes its words, its machine or its when.
        for change in [
            |j: &mut Job| j.text.push('!'),
            |j: &mut Job| j.machine = Some("d_other".into()),
            |j: &mut Job| j.when = When::Now,
            |j: &mut Job| j.at += 1,
        ] {
            let mut x = j.clone();
            change(&mut x);
            assert!(x.verify(&key.public()).is_err());
        }
        j.may_start("d_mac", now + 86_400_000).unwrap();
        assert!(j.may_start("d_other", now).is_err());
        assert!(j.may_start("d_mac", now + WAKE_TTL + 1).is_err());
        let n = job(&key, When::Now, now);
        n.may_start("d_mac", now + 1000).unwrap();
        assert!(n.may_start("d_mac", now + 3_600_000).is_err());
        for w in [When::Review, When::Note] {
            assert!(job(&key, w, now).may_start("d_mac", now).is_err());
        }
    }
}
