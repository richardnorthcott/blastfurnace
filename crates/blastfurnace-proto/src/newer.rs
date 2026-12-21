// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Events made by a newer version of Blastfurnace (spec §4.7): an op kind
//! this code doesn't know, or members it would drop. Their ids and
//! signatures cover the canonical bytes of the event as sent, so they can be
//! checked from the raw JSON without understanding the op.

use crate::{b64, canonical, check_id, unb64, DeviceKey, Op, PublicDeviceKey, EVENT_CTX};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The id of an event as sent.
pub fn raw_id(event: &Value) -> String {
    format!("e_{}", b64(&Sha256::digest(canonical::to_vec(event))))
}

/// Signs an event given as JSON, whatever its op. For tests and vectors:
/// an app only ever signs ops it knows.
pub fn sign_raw(event: Value, key: &DeviceKey) -> Value {
    let sig = key.sign(EVENT_CTX, &canonical::to_vec(&event));
    json!({"id": raw_id(&event), "event": event, "sig": b64(&sig)})
}

/// Checks a signed event from its raw JSON: its id, its device and its
/// signature. `key` is the key of `event.device`, which the caller has
/// checked belongs to `event.author`. Passing says who signed these bytes,
/// and nothing about whether the op makes sense.
pub fn verify_raw(signed: &Value, key: &PublicDeviceKey) -> Result<()> {
    let event = &signed["event"];
    ensure!(event.is_object(), "not an event");
    for m in ["space", "author"] {
        check_id(event[m].as_str().unwrap_or(""))?;
    }
    ensure!(
        event["device"].as_str() == Some(key.id().as_str()),
        "event names a different device"
    );
    ensure!(
        signed["id"].as_str() == Some(raw_id(event).as_str()),
        "event id does not match its content"
    );
    let sig = unb64(signed["sig"].as_str().context("event has no signature")?)?;
    key.verify(EVENT_CTX, &canonical::to_vec(event), &sig)
}

/// Whether this code knows an op kind.
pub fn known_kind(kind: &str) -> bool {
    match serde_json::from_value::<Op>(json!({ "kind": kind })) {
        Ok(_) => true,
        // An unknown one fails on the tag; a known one on a missing member.
        Err(e) => !e.to_string().starts_with("unknown variant"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;

    #[test]
    fn kinds_this_code_knows() {
        for k in ["post_create", "delete", "mls_commit", "commission_set"] {
            assert!(known_kind(k), "{k}");
        }
        for k in ["", "post_created", "hologram_set"] {
            assert!(!known_kind(k), "{k}");
        }
    }

    /// The raw check agrees with the typed one on an event both can read,
    /// and holds for one only the raw check can.
    #[test]
    fn the_raw_check_needs_no_understanding() {
        let key = DeviceKey::generate();
        let public = key.public();
        let ev = Event::new(
            "s_1",
            "u_1",
            &public.id(),
            Op::Delete {
                target: "p_1".into(),
            },
        );
        let signed = ev.clone().sign(&key);
        let mut raw = serde_json::to_value(&ev).unwrap();
        assert_eq!(raw_id(&raw), signed.id);
        verify_raw(&serde_json::to_value(&signed).unwrap(), &public).unwrap();

        raw["op"] = json!({"kind": "hologram_set", "hologram": "h_1", "depth": 3});
        let s = sign_raw(raw.clone(), &key);
        verify_raw(&s, &public).unwrap();
        // Any change to it shows.
        for (path, v) in [
            ("/event/op/depth", json!(4)),
            ("/event/op/kind", json!("post_create")),
            ("/event/author", json!("u_2")),
            ("/id", json!("e_x")),
        ] {
            let mut bad = s.clone();
            *bad.pointer_mut(path).unwrap() = v;
            assert!(verify_raw(&bad, &public).is_err(), "{path}");
        }
        assert!(verify_raw(&s, &DeviceKey::generate().public()).is_err());
    }
}
