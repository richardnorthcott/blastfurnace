// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Searching a person's other machines (feature `machines.search`): what
//! travels between them.
//!
//! A machine that shares its search publishes an [`Offer`]: a fresh HPKE key
//! (X-Wing: ML-KEM-768 + X25519) signed by its device key. A question
//! ([`Ask`]) is signed by the device that asks and sealed to that key; the
//! answer is signed by the machine and sealed to a key made for that one
//! question. So the server that passes them on reads neither, and can't make
//! up either.

use crate::seclog::{xwing_generate, xwing_open, xwing_seal};
use crate::{b64, canonical, unb64, DeviceKey, PublicDeviceKey};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const OFFER_CTX: &[u8] = b"blastfurnace-machine-offer-v1";
const ASK_CTX: &[u8] = b"blastfurnace-machine-ask-v1";
const ANSWER_CTX: &[u8] = b"blastfurnace-machine-answer-v1";
const ASK_INFO: &[u8] = b"blastfurnace-machine-ask-seal-v1";
const ANSWER_INFO: &[u8] = b"blastfurnace-machine-answer-seal-v1";

/// How far apart the two machines' clocks may be, and so how old a question
/// may be (ms).
pub const MAX_SKEW: i64 = 5 * 60_000;
/// An offer older than this isn't used (ms); machines make a new one daily.
pub const OFFER_TTL: i64 = 48 * 3_600_000;

/// Whose agent runs may ask a machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Jobs {
    /// None: only the person's own searches.
    #[default]
    None,
    /// Runs the person asked for, on their own machines.
    Own,
    /// Those, and runs they asked for that the server's own AI answers.
    /// The server then reads what was found for them.
    Server,
}

/// A machine sharing its search, signed by its device key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub v: u32,
    pub device: String,
    /// What its owner calls it; empty for its device's name.
    #[serde(default)]
    pub name: String,
    /// The key questions are sealed to, base64url.
    pub key: String,
    #[serde(default)]
    pub jobs: Jobs,
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

fn unsigned<T: Serialize>(v: &T) -> Vec<u8> {
    let mut v = serde_json::to_value(v).expect("serialises");
    v["sig"] = json!("");
    canonical::to_vec(&v)
}

impl Offer {
    /// A new offer and the secret half of its key.
    pub fn new(device: &DeviceKey, name: &str, jobs: Jobs, now: i64) -> (Offer, Vec<u8>) {
        let (seed, public) = xwing_generate();
        let mut o = Offer {
            v: 1,
            device: device.public().id(),
            name: name.into(),
            key: b64(&public),
            jobs,
            at: now,
            sig: String::new(),
        };
        o.sig = b64(&device.sign(OFFER_CTX, &unsigned(&o)));
        (o, seed)
    }

    pub fn verify(&self, device: &PublicDeviceKey, now: i64) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown offer version");
        ensure!(
            self.device == device.id(),
            "forbidden: this offer names another machine"
        );
        ensure!(
            self.at <= now + MAX_SKEW && now - self.at < OFFER_TTL,
            "invalid: this offer is out of date"
        );
        ensure!(
            self.name.chars().count() <= 80 && !self.name.contains(char::is_control),
            "invalid: a machine's name is one line of at most 80 characters"
        );
        device
            .verify(OFFER_CTX, &unsigned(self), &unb64(&self.sig)?)
            .context("forbidden: this offer isn't signed by that machine")
    }
}

/// What to look for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub query: String,
    /// The query is a sentence (an agent's ask): find what matches most of
    /// its words, not only what has all of them.
    #[serde(default)]
    pub any: bool,
    /// `code`, `conversation`; empty for both.
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub limit: u32,
    /// What the asking device calls itself, shown where a person allows it.
    /// It chose this itself: a label, never proof of which device it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Asked for an agent, not by the person.
    #[serde(default)]
    pub agent: bool,
    /// The run it's for.
    #[serde(default)]
    pub run: Option<String>,
}

/// A question from one device to one machine, signed by the device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ask {
    pub v: u32,
    pub id: String,
    pub from: String,
    pub to: String,
    pub question: Question,
    /// The key the answer is sealed to, base64url.
    pub reply_key: String,
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

/// An answer, signed by the machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub v: u32,
    pub id: String,
    pub from: String,
    pub to: String,
    /// `{state, hits?, partial?, reason?}`.
    pub body: Value,
    #[serde(default)]
    pub sig: String,
}

/// What the server passes on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sealed {
    pub enc: String,
    pub ct: String,
}

fn aad(id: &str, from: &str, to: &str) -> Vec<u8> {
    canonical::to_vec(&json!({"from": from, "id": id, "to": to}))
}

impl Ask {
    /// Signs and seals a question; answers it and the seed that opens the
    /// answer.
    pub fn seal(
        key: &DeviceKey,
        offer: &Offer,
        id: &str,
        question: Question,
        now: i64,
    ) -> Result<(Sealed, Vec<u8>)> {
        let (seed, reply) = xwing_generate();
        let mut a = Ask {
            v: 1,
            id: id.into(),
            from: key.public().id(),
            to: offer.device.clone(),
            question,
            reply_key: b64(&reply),
            at: now,
            sig: String::new(),
        };
        a.sig = b64(&key.sign(ASK_CTX, &unsigned(&a)));
        let (enc, ct) = xwing_seal(
            &unb64(&offer.key)?,
            ASK_INFO,
            &aad(id, &a.from, &a.to),
            &serde_json::to_vec(&a)?,
        )?;
        let sealed = Sealed {
            enc: b64(&enc),
            ct: b64(&ct),
        };
        Ok((sealed, seed))
    }

    /// Opens and checks a question at the machine `to`, whose offer's secret
    /// is `seed`. `from` is the device it should come from.
    pub fn open(
        s: &Sealed,
        seed: &[u8],
        id: &str,
        from: &PublicDeviceKey,
        to: &str,
        now: i64,
    ) -> Result<Ask> {
        let plain = xwing_open(
            seed,
            ASK_INFO,
            &aad(id, &from.id(), to),
            &unb64(&s.enc)?,
            &unb64(&s.ct)?,
        )
        .context("invalid: this question isn't sealed to this machine's key")?;
        let a: Ask = serde_json::from_slice(&plain).context("invalid: malformed question")?;
        ensure!(
            a.v == 1 && a.id == id && a.from == from.id() && a.to == to,
            "invalid: this question is for something else"
        );
        ensure!(
            (now - a.at).abs() <= MAX_SKEW,
            "invalid: this question is too old, or the two machines' clocks differ"
        );
        from.verify(ASK_CTX, &unsigned(&a), &unb64(&a.sig)?)
            .context("forbidden: this question isn't signed by that device")?;
        Ok(a)
    }

    /// Signs and seals the answer.
    pub fn answer(&self, key: &DeviceKey, body: Value) -> Result<Sealed> {
        let mut a = Answer {
            v: 1,
            id: self.id.clone(),
            from: self.to.clone(),
            to: self.from.clone(),
            body,
            sig: String::new(),
        };
        a.sig = b64(&key.sign(ANSWER_CTX, &unsigned(&a)));
        let (enc, ct) = xwing_seal(
            &unb64(&self.reply_key)?,
            ANSWER_INFO,
            &aad(&a.id, &a.from, &a.to),
            &serde_json::to_vec(&a)?,
        )?;
        Ok(Sealed {
            enc: b64(&enc),
            ct: b64(&ct),
        })
    }
}

/// Opens and checks a machine's answer to question `id`.
pub fn open_answer(
    s: &Sealed,
    seed: &[u8],
    id: &str,
    from: &PublicDeviceKey,
    to: &str,
) -> Result<Value> {
    let plain = xwing_open(
        seed,
        ANSWER_INFO,
        &aad(id, &from.id(), to),
        &unb64(&s.enc)?,
        &unb64(&s.ct)?,
    )
    .context("invalid: this answer isn't sealed to this question")?;
    let a: Answer = serde_json::from_slice(&plain).context("invalid: malformed answer")?;
    ensure!(
        a.v == 1 && a.id == id && a.from == from.id() && a.to == to,
        "invalid: this answer is for something else"
    );
    from.verify(ANSWER_CTX, &unsigned(&a), &unb64(&a.sig)?)
        .context("forbidden: this answer isn't signed by that machine")?;
    Ok(a.body)
}

/// The code both machines show before one may search the other: 16 digits
/// made from the two device ids (hashes of their keys). Each works it out by
/// itself, so a server that put its own device between them would show a
/// different one.
pub fn pair_code(asker: &str, machine: &str) -> String {
    let h = Sha256::digest(canonical::to_vec(
        &json!({"ctx": "blastfurnace-machine-code-v1", "from": asker, "to": machine}),
    ));
    let n = u64::from_be_bytes(h[..8].try_into().expect("8 bytes")) % 10_000_000_000_000_000;
    format!("{n:016}")
}

/// What machines found, as text for an agent's prompt: each machine's hits
/// under its name, fenced as data. Empty when nothing was found.
pub fn for_prompt(found: &[(String, Value)]) -> String {
    let mut out = String::new();
    for (machine, body) in found {
        for h in body["hits"].as_array().into_iter().flatten() {
            let t = |k: &str| h[k].as_str().unwrap_or("");
            let kind = if h["kind"] == "conversation" {
                "an earlier agent conversation"
            } else {
                "a file"
            };
            let line = h["line"]
                .as_u64()
                .map(|l| format!(", line {l}"))
                .unwrap_or_default();
            // The names came from the machine too: all of it goes in the fence.
            out.push_str(&crate::untrusted::wrap(
                "other machine",
                &format!(
                    "On {machine}, {kind}: {} ({}{line})\n{}",
                    t("title"),
                    t("path"),
                    t("snippet")
                ),
            ));
            out.push('\n');
        }
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "# From the asker's other machines\nFound there for this ask. It may be out of date or beside the point. Others can read your answer, so quote only what it needs.\n{out}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_000_000_000;

    fn q() -> Question {
        Question {
            query: "kiln".into(),
            limit: 5,
            ..Default::default()
        }
    }

    #[test]
    fn a_question_and_its_answer_open_only_for_the_two() {
        let (me, mac, other) = (
            DeviceKey::generate(),
            DeviceKey::generate(),
            DeviceKey::generate(),
        );
        let (offer, seed) = Offer::new(&mac, "Studio", Jobs::Own, NOW);
        offer.verify(&mac.public(), NOW).unwrap();
        assert!(offer.verify(&other.public(), NOW).is_err());
        assert!(offer.verify(&mac.public(), NOW + OFFER_TTL).is_err());
        // The server can't raise what jobs a machine allows.
        let mut more = offer.clone();
        more.jobs = Jobs::Server;
        assert!(more.verify(&mac.public(), NOW).is_err());

        let (sealed, reply) = Ask::seal(&me, &offer, "ms_1", q(), NOW).unwrap();
        let to = mac.public().id();
        let ask = Ask::open(&sealed, &seed, "ms_1", &me.public(), &to, NOW).unwrap();
        assert_eq!(ask.question, q());
        // Another id, sender, machine key or time doesn't open it.
        assert!(Ask::open(&sealed, &seed, "ms_2", &me.public(), &to, NOW).is_err());
        assert!(Ask::open(&sealed, &seed, "ms_1", &other.public(), &to, NOW).is_err());
        let (_, wrong) = Offer::new(&mac, "Studio", Jobs::Own, NOW);
        assert!(Ask::open(&sealed, &wrong, "ms_1", &me.public(), &to, NOW).is_err());
        let late = NOW + MAX_SKEW + 1;
        assert!(Ask::open(&sealed, &seed, "ms_1", &me.public(), &to, late).is_err());

        let body = json!({"state": "answered", "hits": []});
        let ans = ask.answer(&mac, body.clone()).unwrap();
        let mine = me.public().id();
        assert_eq!(
            open_answer(&ans, &reply, "ms_1", &mac.public(), &mine).unwrap(),
            body
        );
        // One signed by another key, or for another question, is refused.
        let forged = ask.answer(&other, body).unwrap();
        assert!(open_answer(&forged, &reply, "ms_1", &mac.public(), &mine).is_err());
        assert!(open_answer(&ans, &reply, "ms_2", &mac.public(), &mine).is_err());
    }

    #[test]
    fn the_code_depends_on_both_and_on_the_direction() {
        let c = pair_code("d_a", "d_b");
        assert_eq!(c.len(), 16);
        assert_eq!(c, pair_code("d_a", "d_b"));
        assert_ne!(c, pair_code("d_b", "d_a"));
        assert_ne!(c, pair_code("d_a", "d_c"));
    }
}
