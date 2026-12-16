// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A second lock on chosen spaces and posts, on top of signing in.
//!
//! Locked spaces and posts stay hidden on this device (in the app, the
//! terminal app, search, and to agents using `blastfurnace mcp`) until they are
//! unlocked with a passcode, the recovery phrase (12 BIP-39 words, shown
//! once), or Touch ID in the Mac app. They lock again after a few idle
//! minutes. This guards a device that's open and signed in: it doesn't hide
//! anything from other members of the space, and the content stays in the
//! encrypted library underneath.
//!
//! Passcode and phrase are checked against Argon2id hashes; neither is stored.

use crate::Client;
use anyhow::{bail, ensure, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use blastfurnace_proto::{b64, unb64};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use zeroize::Zeroize;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Locks {
    pub spaces: BTreeSet<String>,
    pub posts: BTreeSet<String>,
    pub salt: String,
    pub passcode: String,
    pub phrase: String,
    #[serde(default = "five")]
    pub relock_minutes: u64,
    #[serde(default)]
    pub touch_id: bool,
}

impl Default for Locks {
    fn default() -> Self {
        Locks {
            spaces: BTreeSet::new(),
            posts: BTreeSet::new(),
            salt: String::new(),
            passcode: String::new(),
            phrase: String::new(),
            relock_minutes: 5,
            touch_id: false,
        }
    }
}

fn five() -> u64 {
    5
}

fn hash(salt: &[u8], secret: &str) -> Result<String> {
    let a = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(64 * 1024, 3, 1, Some(32)).map_err(|e| anyhow::anyhow!("{e}"))?,
    );
    let mut out = [0u8; 32];
    a.hash_password_into(secret.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let h = b64(&out);
    out.zeroize();
    Ok(h)
}

fn normalise_phrase(p: &str) -> String {
    p.split_whitespace()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

impl Client {
    pub fn locks(&self) -> Result<Locks> {
        self.with_store(|s| {
            Ok(s.meta_get("locks")?
                .map(|j| serde_json::from_str(&j))
                .transpose()?
                .unwrap_or_default())
        })
    }

    fn save_locks(&self, l: &Locks) -> Result<()> {
        self.with_store(|s| s.meta_set("locks", &serde_json::to_string(l)?))
    }

    /// Unlocked, and not idle past the relock time.
    pub fn is_unlocked(&self) -> bool {
        let Ok(l) = self.locks() else { return false };
        let mut g = match self.unlocked_at.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        match *g {
            Some(t) if t.elapsed() < Duration::from_secs(l.relock_minutes.max(1) * 60) => {
                *g = Some(Instant::now());
                true
            }
            _ => {
                *g = None;
                false
            }
        }
    }

    fn set_unlocked(&self, on: bool) {
        if let Ok(mut g) = self.unlocked_at.lock() {
            *g = on.then(Instant::now);
        }
    }

    /// Opens the lock after Touch ID in the app (called only through the
    /// app's own FFI entry point, never from an action).
    pub fn unlock_biometric(&self) -> Result<()> {
        ensure!(
            self.locks()?.touch_id,
            "Touch ID isn't turned on for locked items"
        );
        self.set_unlocked(true);
        Ok(())
    }

    pub fn has_locks(&self) -> bool {
        self.locks()
            .map(|l| !l.spaces.is_empty() || !l.posts.is_empty())
            .unwrap_or(false)
    }

    /// Whether a space or post is hidden right now.
    pub fn hidden(&self, space: Option<&str>, post: Option<&str>) -> bool {
        if !self.has_locks() || self.is_unlocked() {
            return false;
        }
        let l = self.locks().unwrap_or_default();
        space.is_some_and(|s| l.spaces.contains(s)) || post.is_some_and(|p| l.posts.contains(p))
    }

    pub(crate) fn lock_action(&self, action: &str, r: &Value) -> Result<Value> {
        let os = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
        match action {
            "lock_setup" => {
                let mut l = self.locks()?;
                ensure!(
                    l.passcode.is_empty() || self.is_unlocked(),
                    "unlock first to change the passcode"
                );
                let mut pass = os("passcode").context("passcode is required")?;
                ensure!(
                    pass.chars().count() >= 6,
                    "a passcode of at least 6 characters"
                );
                let mut salt = [0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut salt);
                let mut entropy = [0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut entropy);
                let phrase = bip39::Mnemonic::from_entropy(&entropy)
                    .map_err(|e| anyhow::anyhow!("{e}"))?
                    .to_string();
                entropy.zeroize();
                l.salt = b64(&salt);
                l.passcode = hash(&salt, &pass)?;
                l.phrase = hash(&salt, &normalise_phrase(&phrase))?;
                pass.zeroize();
                if let Some(t) = r.get("touch_id").and_then(Value::as_bool) {
                    l.touch_id = t;
                }
                if l.relock_minutes == 0 {
                    l.relock_minutes = 5;
                }
                self.save_locks(&l)?;
                self.set_unlocked(true);
                Ok(
                    json!({ "recovery_phrase": phrase, "note": "Write the recovery phrase down; it isn't shown again and opens the lock if the passcode is lost." }),
                )
            }
            "unlock" => {
                let l = self.locks()?;
                ensure!(!l.passcode.is_empty(), "no lock is set up");
                let salt = unb64(&l.salt)?;
                let ok = match (os("passcode"), os("phrase")) {
                    (Some(mut p), _) => {
                        let h = hash(&salt, &p)?;
                        p.zeroize();
                        h == l.passcode
                    }
                    (None, Some(p)) => hash(&salt, &normalise_phrase(&p))? == l.phrase,
                    _ => bail!("give the passcode or the recovery phrase"),
                };
                if !ok {
                    // Slow down guessing.
                    std::thread::sleep(Duration::from_millis(800));
                    bail!("forbidden: that doesn't open the lock");
                }
                self.set_unlocked(true);
                Ok(json!({ "unlocked": true, "relock_minutes": l.relock_minutes }))
            }
            "relock" => {
                self.set_unlocked(false);
                Ok(json!({ "unlocked": false }))
            }
            "lock" | "lock_remove" => {
                let mut l = self.locks()?;
                ensure!(
                    !l.passcode.is_empty(),
                    "set a passcode first with lock_setup"
                );
                if action == "lock_remove" {
                    ensure!(self.is_unlocked(), "unlock first");
                }
                let on = action == "lock";
                match (os("space"), os("post")) {
                    (Some(s), _) => {
                        if on {
                            l.spaces.insert(s)
                        } else {
                            l.spaces.remove(&s)
                        };
                    }
                    (None, Some(p)) => {
                        if on {
                            l.posts.insert(p)
                        } else {
                            l.posts.remove(&p)
                        };
                    }
                    _ => bail!("give a space or a post"),
                }
                self.save_locks(&l)?;
                Ok(json!({ "spaces": l.spaces, "posts": l.posts }))
            }
            "lock_settings" => {
                ensure!(self.is_unlocked(), "unlock first");
                let mut l = self.locks()?;
                if let Some(m) = r.get("relock_minutes").and_then(Value::as_u64) {
                    ensure!((1..=240).contains(&m), "relock after 1 to 240 minutes");
                    l.relock_minutes = m;
                }
                if let Some(t) = r.get("touch_id").and_then(Value::as_bool) {
                    l.touch_id = t;
                }
                self.save_locks(&l)?;
                Ok(json!({ "relock_minutes": l.relock_minutes, "touch_id": l.touch_id }))
            }
            _ => {
                let l = self.locks()?;
                Ok(
                    json!({ "set_up": !l.passcode.is_empty(), "unlocked": self.is_unlocked(), "spaces": l.spaces, "posts": l.posts,
                           "relock_minutes": l.relock_minutes, "touch_id": l.touch_id }),
                )
            }
        }
    }

    /// Masks what's locked in an action's answer: any object that belongs
    /// to a locked space or post keeps its ids but loses its words.
    pub(crate) fn mask(&self, v: &mut Value) {
        if !self.has_locks() || self.is_unlocked() {
            return;
        }
        let l = self.locks().unwrap_or_default();
        mask_value(v, &l, false);
    }
}

fn locked_obj(o: &serde_json::Map<String, Value>, l: &Locks) -> bool {
    let s = |k: &str| o.get(k).and_then(Value::as_str);
    s("space").is_some_and(|x| l.spaces.contains(x))
        || s("post").is_some_and(|x| l.posts.contains(x))
        || s("id").is_some_and(|x| l.posts.contains(x) || l.spaces.contains(x))
}

const WORDS: &[&str] = &[
    "title",
    "post_title",
    "preview",
    "body",
    "snippet",
    "text",
    "summary",
    "topic",
    "subject",
    "excerpt",
    "name_hint",
];

fn mask_value(v: &mut Value, l: &Locks, inside: bool) {
    match v {
        Value::Object(o) => {
            let here = inside || locked_obj(o, l);
            if here {
                for k in WORDS {
                    if let Some(x) = o.get_mut(*k) {
                        if x.is_string() {
                            *x = json!(if *k == "title" { "🔒 Locked" } else { "" });
                        }
                    }
                }
                for k in ["latest", "comments", "steps", "messages"] {
                    if let Some(x) = o.get_mut(k) {
                        *x = json!([]);
                    }
                }
                o.insert("locked".into(), json!(true));
            }
            for (_, x) in o.iter_mut() {
                mask_value(x, l, here);
            }
        }
        Value::Array(a) => {
            for x in a {
                mask_value(x, l, inside);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_locked_things() {
        let l = Locks {
            spaces: ["s_1".to_string()].into(),
            posts: ["p_9".to_string()].into(),
            ..Default::default()
        };
        let mut v = json!([
            {"id": "p_1", "space": "s_1", "title": "Secret plan", "latest": [{"body": "x"}]},
            {"id": "p_2", "space": "s_2", "title": "Lunch"},
            {"id": "p_9", "space": "s_2", "title": "Salaries", "body": "…"},
        ]);
        mask_value(&mut v, &l, false);
        assert_eq!(v[0]["title"], "🔒 Locked");
        assert_eq!(v[0]["latest"], json!([]));
        assert_eq!(v[1]["title"], "Lunch");
        assert_eq!(v[2]["body"], "");
    }
}
