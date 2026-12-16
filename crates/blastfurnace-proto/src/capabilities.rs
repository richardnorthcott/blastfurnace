// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Versions and capabilities: what each side speaks, and what they agree on.
//!
//! A server says what it is at `GET /.well-known/blastfurnace`: the protocol
//! versions it can speak, its software version, and its features, each with
//! its own version number. A client (or another server) reads that before it
//! does anything else and calls [`negotiate`] with its own [`Capabilities`].
//! The answer is the protocol version both sides use and the features both
//! have; neither side may use a feature the other lacks.
//!
//! The rules, so servers and clients of different ages keep working together:
//!
//! - **Protocol versions** are whole numbers. Each side speaks every version
//!   from its `min_version` to its `version`; the highest version in both
//!   ranges is used. No overlap means they can't talk, and the error says
//!   which side to update.
//! - **Features** are names with a version number. A feature only one side
//!   has is left unused, never an error. A newer version of a feature must
//!   still answer the requests of every older version of it, so both sides
//!   use the lower of their two numbers.
//! - **Unknown fields** in the capability document are ignored, so more can
//!   be added without a new protocol version.
//! - **Changes while connected:** the server sends a `digest` of its
//!   capabilities with every sync, so clients notice an upgrade (or a feature
//!   being switched on or off) without reconnecting.

use crate::{canonical, PROTOCOL_VERSION};
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// The protocol's name, as servers give it.
pub const PROTOCOL: &str = "blastfurnace";
/// The oldest protocol version this code can still speak.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// What one side (a client, a server, or a server acting as a peer) speaks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Always [`PROTOCOL`].
    pub protocol: String,
    /// The newest protocol version spoken.
    pub version: u32,
    /// The oldest protocol version still spoken.
    pub min_version: u32,
    /// The software and its version, such as `blastfurnace-server/0.1.0`.
    /// For people and bug reports only: decisions use `version` and
    /// `features`, never this.
    pub software: String,
    /// Feature name to that feature's version.
    #[serde(default)]
    pub features: BTreeMap<String, u32>,
    /// A short hash of everything above; it changes when anything does.
    #[serde(default)]
    pub digest: String,
}

impl Capabilities {
    /// This code's protocol range, with the given software name and features.
    pub fn new<'a>(software: &str, features: impl IntoIterator<Item = (&'a str, u32)>) -> Self {
        let mut c = Self {
            protocol: PROTOCOL.to_string(),
            version: PROTOCOL_VERSION,
            min_version: MIN_PROTOCOL_VERSION,
            software: software.to_string(),
            features: features
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            digest: String::new(),
        };
        c.digest = c.compute_digest();
        c
    }

    fn compute_digest(&self) -> String {
        let v = json!({
            "protocol": self.protocol,
            "version": self.version,
            "min_version": self.min_version,
            "software": self.software,
            "features": self.features,
        });
        hex::encode(&Sha256::digest(canonical::to_vec(&v))[..8])
    }

    /// Read a capability document, as served at `/.well-known/blastfurnace`.
    ///
    /// Servers from before capabilities existed sent only `protocol` and
    /// `version`; they're read as speaking just that version, with no
    /// features listed.
    pub fn from_json(v: &Value) -> Result<Self> {
        let protocol = v["protocol"].as_str().unwrap_or_default();
        ensure!(
            protocol == PROTOCOL,
            "that address isn't a Blastfurnace server"
        );
        let version = v["version"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1);
        let min_version = v["min_version"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(version)
            .min(version);
        let features = match v.get("features") {
            Some(Value::Object(m)) => m
                .iter()
                .filter_map(|(k, n)| Some((k.clone(), u32::try_from(n.as_u64()?).ok()?)))
                .collect(),
            _ => BTreeMap::new(),
        };
        let mut c = Self {
            protocol: protocol.to_string(),
            version,
            min_version,
            software: v["software"].as_str().unwrap_or_default().to_string(),
            features,
            digest: String::new(),
        };
        c.digest = match v["digest"].as_str() {
            Some(d) if !d.is_empty() => d.to_string(),
            _ => c.compute_digest(),
        };
        Ok(c)
    }

    /// The version of a feature, if this side has it.
    pub fn feature(&self, name: &str) -> Option<u32> {
        self.features.get(name).copied()
    }

    /// Whether this side has a feature, at `min` or newer.
    pub fn has(&self, name: &str, min: u32) -> bool {
        self.feature(name).is_some_and(|v| v >= min)
    }
}

/// What two sides agreed to use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    /// The protocol version both sides use.
    pub version: u32,
    /// Features both sides have, at the version both understand.
    pub features: BTreeMap<String, u32>,
    /// Features only this side has (left unused with this peer).
    pub only_here: Vec<String>,
    /// Features only the other side has (left unused with this peer).
    pub only_there: Vec<String>,
}

impl Agreement {
    /// Whether both sides have a feature, at `min` or newer.
    pub fn has(&self, name: &str, min: u32) -> bool {
        self.features.get(name).is_some_and(|v| *v >= min)
    }
}

/// Work out what `here` and `there` can use together.
pub fn negotiate(here: &Capabilities, there: &Capabilities) -> Result<Agreement> {
    ensure!(
        there.protocol == PROTOCOL,
        "that address isn't a Blastfurnace server"
    );
    let top = here.version.min(there.version);
    let bottom = here.min_version.max(there.min_version);
    if top < bottom {
        if there.version < here.min_version {
            bail!(
                "too old: the other side speaks Blastfurnace protocol {}–{} ({}) and this one needs {} or newer; the other side needs updating",
                there.min_version,
                there.version,
                there.software,
                here.min_version
            );
        }
        bail!(
            "too new: the other side needs Blastfurnace protocol {} or newer ({}) and this one speaks up to {}; update this side",
            there.min_version,
            there.software,
            here.version
        );
    }
    let mut features = BTreeMap::new();
    let mut only_here = Vec::new();
    for (k, v) in &here.features {
        match there.features.get(k) {
            Some(w) => {
                features.insert(k.clone(), (*v).min(*w));
            }
            None => only_here.push(k.clone()),
        }
    }
    let only_there = there
        .features
        .keys()
        .filter(|k| !here.features.contains_key(*k))
        .cloned()
        .collect();
    Ok(Agreement {
        version: top,
        features,
        only_here,
        only_there,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(min: u32, max: u32, f: &[(&str, u32)]) -> Capabilities {
        let mut c = Capabilities::new("test/1", f.iter().copied());
        c.min_version = min;
        c.version = max;
        c.digest = c.compute_digest();
        c
    }

    #[test]
    fn agrees_on_the_highest_shared_version_and_common_features() {
        let a = caps(1, 3, &[("posts", 2), ("bellows", 1), ("mls", 1)]);
        let b = caps(2, 4, &[("posts", 1), ("bellows", 3), ("federation", 1)]);
        let g = negotiate(&a, &b).unwrap();
        assert_eq!(g.version, 3);
        assert_eq!(g.features["posts"], 1);
        assert_eq!(g.features["bellows"], 1);
        assert!(!g.has("mls", 1));
        assert_eq!(g.only_here, vec!["mls".to_string()]);
        assert_eq!(g.only_there, vec!["federation".to_string()]);
        assert_eq!(negotiate(&b, &a).unwrap().version, 3);
    }

    #[test]
    fn says_which_side_to_update() {
        let old = caps(1, 1, &[]);
        let new = caps(3, 4, &[]);
        let e = negotiate(&new, &old).unwrap_err().to_string();
        assert!(e.starts_with("too old"), "{e}");
        let e = negotiate(&old, &new).unwrap_err().to_string();
        assert!(e.starts_with("too new"), "{e}");
    }

    #[test]
    fn reads_old_and_new_documents() {
        let old =
            Capabilities::from_json(&json!({"protocol": "blastfurnace", "version": 1})).unwrap();
        assert_eq!((old.min_version, old.version), (1, 1));
        assert!(old.features.is_empty());
        let c = Capabilities::new("x/1", [("posts", 1)]);
        let back = Capabilities::from_json(&serde_json::to_value(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert!(Capabilities::from_json(&json!({"protocol": "other"})).is_err());
        // Unknown fields and odd feature values are ignored.
        let odd = Capabilities::from_json(
            &json!({"protocol": "blastfurnace", "version": 1, "features": {"a": 1, "b": "x"}, "extra": true}),
        )
        .unwrap();
        assert_eq!(odd.features.len(), 1);
    }

    #[test]
    fn digest_follows_changes() {
        let a = Capabilities::new("x/1", [("posts", 1)]);
        let b = Capabilities::new("x/1", [("posts", 2)]);
        assert_ne!(a.digest, b.digest);
        assert_eq!(a.digest, Capabilities::new("x/1", [("posts", 1)]).digest);
    }
}
