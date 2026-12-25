// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! An agent's run asking a person for a secret (feature
//! `agents.secret_requests`): what travels between the device that runs the
//! agent and the device the person answers on.
//!
//! The device that runs the agent makes an HPKE key (X-Wing: ML-KEM-768 +
//! X25519) for that one request and signs the request ([`Ask`]) with its
//! device key. The person's device checks the signature, signs the value and
//! seals it to that key ([`Ask::seal`]), bound to the request, run, agent,
//! device, name, form and expiry. So the server that passes both on can't
//! read a value, or change the key in a device's request. Which devices are
//! whose is for the caller to check: this module takes the keys it's given.

use crate::seclog::{xwing_generate, xwing_open, xwing_seal};
use crate::{b64, canonical, unb64, DeviceKey, PublicDeviceKey};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const ASK_CTX: &[u8] = b"blastfurnace-secret-ask-v1";
const ANSWER_CTX: &[u8] = b"blastfurnace-secret-answer-v1";
const ANSWER_INFO: &[u8] = b"blastfurnace-secret-answer-seal-v1";

/// How long a request may wait for its answer, and the answer for the
/// device that asked (ms).
pub const TTL: i64 = 24 * 3_600_000;
/// How far apart the two devices' clocks may be (ms).
pub const MAX_SKEW: i64 = 5 * 60_000;
pub const MAX_PURPOSE: usize = 300;
/// The longest value, in bytes.
pub const MAX_VALUE: usize = 64 * 1024;
/// The shortest, in characters: a shorter one couldn't be taken out of what
/// the agent writes without spoiling the rest.
pub const MIN_VALUE: usize = 6;

/// How the agent gets the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Form {
    /// A private file, and a variable for commands started afterwards.
    Env,
    /// A private file only.
    File,
}

/// A request, signed by the device that runs the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ask {
    pub v: u32,
    pub id: String,
    pub run: String,
    pub space: String,
    pub post: String,
    /// The agent's account.
    pub agent: String,
    /// The device that asks and runs the agent.
    pub node: String,
    pub name: String,
    /// The agent's own words.
    pub purpose: String,
    /// The key the value is sealed to, made for this request, base64url.
    pub key: String,
    pub at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub sig: String,
}

/// What is sealed: the value, signed by the device it was typed on.
#[derive(Serialize, Deserialize)]
struct Answer {
    v: u32,
    /// The hash of the whole request.
    ask: String,
    #[serde(rename = "as")]
    form: Form,
    from: String,
    value: String,
    at: i64,
    #[serde(default)]
    sig: String,
}

impl Drop for Answer {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.value);
    }
}

/// What the server holds until the device that asked takes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sealed {
    pub enc: String,
    pub ct: String,
}

fn unsigned<T: Serialize>(v: &T) -> Zeroizing<Vec<u8>> {
    let mut v = serde_json::to_value(v).expect("serialises");
    v["sig"] = json!("");
    let out = Zeroizing::new(canonical::to_vec(&v));
    if let Some(Value::String(s)) = v.get_mut("value") {
        zeroize::Zeroize::zeroize(s);
    }
    out
}

/// Whether an agent may ask for a secret by this name: capitals, digits and
/// `_`, and not a variable that decides which code runs, where commands
/// connect or what Blastfurnace itself reads.
pub fn check_name(name: &str) -> Result<()> {
    let b = name.as_bytes();
    ensure!(
        (1..=64).contains(&b.len())
            && b[0].is_ascii_uppercase()
            && b.iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_'),
        "invalid: a secret's name is 1 to 64 capitals, digits and _, starting with a letter"
    );
    const PREFIXES: &[&str] = &[
        "BLASTFURNACE_",
        "LD_",
        "DYLD_",
        "GIT_",
        "LC_",
        "XDG_",
        "NPM_CONFIG_",
        "BASH_FUNC_",
        "CARGO_BUILD_",
        "CARGO_TARGET_",
    ];
    const SUFFIXES: &[&str] = &["_PROXY", "_BASE_URL"];
    const NAMES: &[&str] = &[
        "PATH",
        "HOME",
        "SHELL",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "TERM",
        "LANG",
        "PWD",
        "IFS",
        "ENV",
        "BASH_ENV",
        "SHELLOPTS",
        "BASHOPTS",
        "PROMPT_COMMAND",
        "PS4",
        "CDPATH",
        "ZDOTDIR",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "NODE_OPTIONS",
        "NODE_PATH",
        "NODE_EXTRA_CA_CERTS",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONSTARTUP",
        "PERL5LIB",
        "PERL5OPT",
        "RUBYLIB",
        "RUBYOPT",
        "CLASSPATH",
        "JAVA_TOOL_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "MAKEFLAGS",
        "GOFLAGS",
        "RUSTC",
        "RUSTC_WRAPPER",
        "RUSTFLAGS",
        "SSH_ASKPASS",
        "SSH_AUTH_SOCK",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
    ];
    ensure!(
        !NAMES.contains(&name)
            && !PREFIXES.iter().any(|p| name.starts_with(p))
            && !SUFFIXES.iter().any(|s| name.ends_with(s)),
        "forbidden: {name} changes how programs run, so an agent can't ask for it"
    );
    Ok(())
}

/// The purpose as one short line, with what looks like a secret taken out.
pub fn clean_purpose(p: &str) -> String {
    let p: String = p
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .collect();
    let p = crate::firewall::redact(p.trim()).0;
    p.chars().take(MAX_PURPOSE).collect()
}

/// Whether a value can be sent.
pub fn check_value(value: &str) -> Result<()> {
    ensure!(
        value.len() <= MAX_VALUE,
        "invalid: a value is at most 64 KB"
    );
    ensure!(
        value.trim().chars().count() >= MIN_VALUE,
        "invalid: a value has at least {MIN_VALUE} characters"
    );
    ensure!(!value.contains('\0'), "invalid: a value is text");
    Ok(())
}

/// What an [`Ask`] is about.
#[derive(Debug, Clone)]
pub struct About<'a> {
    pub run: &'a str,
    pub space: &'a str,
    pub post: &'a str,
    pub agent: &'a str,
    pub name: &'a str,
    pub purpose: &'a str,
}

impl Ask {
    /// A new request, and the seed that opens its answer.
    pub fn new(
        device: &DeviceKey,
        about: &About<'_>,
        now: i64,
    ) -> Result<(Ask, Zeroizing<Vec<u8>>)> {
        check_name(about.name)?;
        let (seed, public) = xwing_generate();
        let mut a = Ask {
            v: 1,
            id: crate::new_id("sr"),
            run: about.run.into(),
            space: about.space.into(),
            post: about.post.into(),
            agent: about.agent.into(),
            node: device.public().id(),
            name: about.name.into(),
            purpose: clean_purpose(about.purpose),
            key: b64(&public),
            at: now,
            expires_at: now + TTL,
            sig: String::new(),
        };
        a.sig = b64(&device.sign(ASK_CTX, &unsigned(&a)));
        Ok((a, Zeroizing::new(seed)))
    }

    /// Checks the request: its shape, its time, and that `device` (the one
    /// it names) signed it.
    pub fn verify(&self, device: &PublicDeviceKey, now: i64) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown request version");
        ensure!(
            self.node == device.id(),
            "forbidden: this request names another device"
        );
        check_name(&self.name)?;
        ensure!(
            self.purpose == clean_purpose(&self.purpose),
            "invalid: a purpose is one line of at most {MAX_PURPOSE} characters with no secret in it"
        );
        ensure!(
            self.at <= now + MAX_SKEW
                && self.expires_at > self.at
                && self.expires_at - self.at <= TTL,
            "invalid: this request's times are wrong, or the two devices' clocks differ"
        );
        ensure!(now < self.expires_at, "invalid: this request has expired");
        device
            .verify(ASK_CTX, &unsigned(self), &unb64(&self.sig)?)
            .context("forbidden: this request isn't signed by the device it names")
    }

    fn hash(&self) -> String {
        hex::encode(Sha256::digest(canonical::to_vec(
            &serde_json::to_value(self).expect("serialises"),
        )))
    }

    fn aad(&self, form: Form) -> Vec<u8> {
        canonical::to_vec(&json!({
            "request": self.id, "run": self.run, "agent": self.agent, "node": self.node,
            "name": self.name, "as": form, "expires_at": self.expires_at,
        }))
    }

    /// Signs `value` with the answering device's key and seals it to the
    /// request's. Call [`Ask::verify`] first.
    pub fn seal(&self, key: &DeviceKey, form: Form, value: &str, now: i64) -> Result<Sealed> {
        check_value(value)?;
        let mut a = Answer {
            v: 1,
            ask: self.hash(),
            form,
            from: key.public().id(),
            value: value.into(),
            at: now,
            sig: String::new(),
        };
        a.sig = b64(&key.sign(ANSWER_CTX, &unsigned(&a)));
        let (enc, ct) = xwing_seal(
            &unb64(&self.key)?,
            ANSWER_INFO,
            &self.aad(form),
            &Zeroizing::new(serde_json::to_vec(&a)?),
        )?;
        Ok(Sealed {
            enc: b64(&enc),
            ct: b64(&ct),
        })
    }

    /// Opens the answer on the device that asked. `from` is the device it
    /// should come from: the caller checks whose that is.
    pub fn open(
        &self,
        seed: &[u8],
        s: &Sealed,
        form: Form,
        from: &PublicDeviceKey,
        now: i64,
    ) -> Result<Zeroizing<String>> {
        ensure!(now < self.expires_at, "invalid: this request has expired");
        let plain = Zeroizing::new(
            xwing_open(
                seed,
                ANSWER_INFO,
                &self.aad(form),
                &unb64(&s.enc)?,
                &unb64(&s.ct)?,
            )
            .context("invalid: this answer isn't sealed to this request")?,
        );
        let mut a: Answer = serde_json::from_slice(&plain).context("invalid: malformed answer")?;
        ensure!(
            a.v == 1 && a.ask == self.hash() && a.form == form && a.from == from.id(),
            "invalid: this answer is for something else"
        );
        from.verify(ANSWER_CTX, &unsigned(&a), &unb64(&a.sig)?)
            .context("forbidden: this answer isn't signed by that device")?;
        check_value(&a.value)?;
        Ok(Zeroizing::new(std::mem::take(&mut a.value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_000_000_000;

    fn about<'a>(name: &'a str, purpose: &'a str) -> About<'a> {
        About {
            run: "r_1",
            space: "s_1",
            post: "p_1",
            agent: "a_1",
            name,
            purpose,
        }
    }

    #[test]
    fn a_value_opens_only_for_the_request_it_answers() {
        let (node, me, other) = (
            DeviceKey::generate(),
            DeviceKey::generate(),
            DeviceKey::generate(),
        );
        let (ask, seed) = Ask::new(&node, &about("DEPLOY_KEY", "To deploy"), NOW).unwrap();
        ask.verify(&node.public(), NOW).unwrap();
        assert!(ask.verify(&other.public(), NOW).is_err());
        let s = ask.seal(&me, Form::Env, "hunter2-hunter2", NOW).unwrap();
        assert!(!serde_json::to_string(&s).unwrap().contains("hunter2"));
        let open = |a: &Ask, seed: &[u8], f, from: &DeviceKey, now| {
            a.open(seed, &s, f, &from.public(), now)
        };
        assert_eq!(
            open(&ask, &seed, Form::Env, &me, NOW).unwrap().as_str(),
            "hunter2-hunter2"
        );
        // Another form, sender, key or a late one.
        assert!(open(&ask, &seed, Form::File, &me, NOW).is_err());
        assert!(open(&ask, &seed, Form::Env, &other, NOW).is_err());
        assert!(open(&ask, &seed, Form::Env, &me, ask.expires_at).is_err());
        let (_, wrong) = Ask::new(&node, &about("DEPLOY_KEY", "To deploy"), NOW).unwrap();
        assert!(open(&ask, &wrong, Form::Env, &me, NOW).is_err());
        // Anything about the request changed: neither verifies nor opens.
        type Change = fn(&mut Ask);
        let changes: [Change; 9] = [
            |a| a.id = "sr_other".into(),
            |a| a.run = "r_2".into(),
            |a| a.agent = "a_2".into(),
            |a| a.node = "d_2".into(),
            |a| a.name = "OTHER_KEY".into(),
            |a| a.purpose = "Something else".into(),
            |a| a.post = "p_2".into(),
            |a| a.space = "s_2".into(),
            |a| a.expires_at -= 1,
        ];
        for change in changes {
            let mut x = ask.clone();
            change(&mut x);
            assert!(x.verify(&node.public(), NOW).is_err(), "{x:?}");
            assert!(open(&x, &seed, Form::Env, &me, NOW).is_err(), "{x:?}");
        }
        // The server can't swap in a key of its own.
        let mut x = ask.clone();
        x.key = b64(&xwing_generate().1);
        assert!(x.verify(&node.public(), NOW).is_err());
    }

    #[test]
    fn names_that_change_how_programs_run_are_refused() {
        for ok in [
            "DEPLOY_KEY",
            "GITHUB_TOKEN",
            "A",
            "NODE_AUTH_TOKEN",
            "S3_KEY",
        ] {
            check_name(ok).unwrap();
        }
        for no in [
            "",
            "lower",
            "1A",
            "A-B",
            "A B",
            "A=B",
            "BLASTFURNACE_KEY",
            "PATH",
            "HOME",
            "SHELL",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "PYTHONPATH",
            "HTTPS_PROXY",
            "GIT_SSH_COMMAND",
            "BASH_ENV",
            "OPENAI_BASE_URL",
        ] {
            assert!(check_name(no).is_err(), "{no}");
        }
        assert!(check_name(&"A".repeat(65)).is_err());
    }

    #[test]
    fn a_purpose_is_one_line_with_no_secret_in_it() {
        assert_eq!(clean_purpose(" a\nb\u{202e}c "), "a bc");
        let key = format!("ghp_{}", "a1B2".repeat(9));
        assert!(!clean_purpose(&format!("use {key}")).contains(&key));
        assert_eq!(clean_purpose(&"x".repeat(400)).chars().count(), 300);
        assert!(check_value("12345").is_err());
        assert!(check_value(&"x".repeat(MAX_VALUE + 1)).is_err());
    }
}
