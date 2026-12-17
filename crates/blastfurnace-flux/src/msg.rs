// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Messages between a client and a relay (NIP-01), relay authentication
//! (NIP-42) and filter matching.

use crate::event::{Event, Keys, Unsigned};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

/// What a relay sends.
#[derive(Debug, Clone, PartialEq)]
pub enum RelayMsg {
    /// `["EVENT", sub, event]`. The event is unchecked.
    Event { sub: String, event: Value },
    /// `["OK", id, accepted, message]`.
    Ok {
        id: String,
        accepted: bool,
        message: String,
    },
    /// `["EOSE", sub]`: stored events end, live ones follow.
    Eose(String),
    /// `["CLOSED", sub, message]`.
    Closed { sub: String, message: String },
    /// `["NOTICE", message]`.
    Notice(String),
    /// `["AUTH", challenge]` (NIP-42).
    Auth(String),
    /// Anything else (COUNT, NIP-45, a newer message).
    Other,
}

pub fn parse_relay(text: &str) -> Result<RelayMsg> {
    let v: Value = serde_json::from_str(text).context("relay sent something that isn't JSON")?;
    let a = v.as_array().context("relay message isn't an array")?;
    let s = |i: usize| a.get(i).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(match a.first().and_then(Value::as_str) {
        Some("EVENT") => RelayMsg::Event {
            sub: s(1),
            event: a.get(2).cloned().unwrap_or(Value::Null),
        },
        Some("OK") => RelayMsg::Ok {
            id: s(1),
            accepted: a.get(2).and_then(Value::as_bool).unwrap_or(false),
            message: s(3),
        },
        Some("EOSE") => RelayMsg::Eose(s(1)),
        Some("CLOSED") => RelayMsg::Closed {
            sub: s(1),
            message: s(2),
        },
        Some("NOTICE") => RelayMsg::Notice(s(1)),
        Some("AUTH") => RelayMsg::Auth(s(1)),
        Some(_) => RelayMsg::Other,
        None => bail!("relay message has no type"),
    })
}

/// What a client sends.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMsg {
    Event(Value),
    Req { sub: String, filters: Vec<Value> },
    Close(String),
    Auth(Value),
}

/// Parses a client's message (for relays, and the stand-in relay in tests).
pub fn parse_client(text: &str) -> Result<ClientMsg> {
    let v: Value = serde_json::from_str(text)?;
    let a = v.as_array().context("not an array")?;
    let s = |i: usize| a.get(i).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(match a.first().and_then(Value::as_str) {
        Some("EVENT") => ClientMsg::Event(a.get(1).cloned().unwrap_or(Value::Null)),
        Some("REQ") => ClientMsg::Req {
            sub: s(1),
            filters: a.iter().skip(2).cloned().collect(),
        },
        Some("CLOSE") => ClientMsg::Close(s(1)),
        Some("AUTH") => ClientMsg::Auth(a.get(1).cloned().unwrap_or(Value::Null)),
        _ => bail!("unknown client message"),
    })
}

pub fn req(sub: &str, filters: &[Value]) -> String {
    let mut a = vec![json!("REQ"), json!(sub)];
    a.extend(filters.iter().cloned());
    Value::Array(a).to_string()
}

pub fn close(sub: &str) -> String {
    json!(["CLOSE", sub]).to_string()
}

pub fn event(ev: &Event) -> String {
    json!(["EVENT", ev]).to_string()
}

pub fn auth(ev: &Event) -> String {
    json!(["AUTH", ev]).to_string()
}

/// NIP-42's answer to a challenge: an ephemeral kind 22242 event naming
/// the relay and the challenge.
pub fn auth_event(keys: &Keys, relay: &str, challenge: &str, now: u64) -> Event {
    Unsigned::new(crate::kind::AUTH, "", now)
        .tag(&["relay", relay])
        .tag(&["challenge", challenge])
        .sign(keys)
}

/// The machine-readable prefix of an OK or CLOSED message (`auth-required`,
/// `restricted`, `duplicate`, `invalid`, `blocked`, `rate-limited`, …).
pub fn prefix(message: &str) -> &str {
    message.split_once(':').map(|(p, _)| p.trim()).unwrap_or("")
}

/// Does `ev` match a NIP-01 filter? (ids, authors, kinds, `#x` tags, since,
/// until; all must hold, an empty list matches nothing.)
pub fn matches(filter: &Value, ev: &Event) -> bool {
    let Some(f) = filter.as_object() else {
        return false;
    };
    for (k, v) in f {
        let list = || v.as_array().cloned().unwrap_or_default();
        let ok = match k.as_str() {
            "ids" => list().iter().any(|x| x.as_str() == Some(&ev.id)),
            "authors" => list().iter().any(|x| x.as_str() == Some(&ev.pubkey)),
            "kinds" => list()
                .iter()
                .any(|x| x.as_u64() == Some(u64::from(ev.kind))),
            "since" => v.as_u64().is_none_or(|s| ev.created_at >= s),
            "until" => v.as_u64().is_none_or(|u| ev.created_at <= u),
            "limit" | "search" => true,
            t if t.len() == 2 && t.starts_with('#') => {
                let name = &t[1..];
                let want = list();
                ev.values(name)
                    .any(|val| want.iter().any(|w| w.as_str() == Some(val)))
            }
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        assert_eq!(
            parse_relay(r#"["OK","ab",false,"auth-required: sign in first"]"#).unwrap(),
            RelayMsg::Ok {
                id: "ab".into(),
                accepted: false,
                message: "auth-required: sign in first".into()
            }
        );
        assert_eq!(prefix("auth-required: sign in first"), "auth-required");
        assert_eq!(prefix("no prefix here"), "");
        assert_eq!(
            parse_relay(r#"["AUTH","chal"]"#).unwrap(),
            RelayMsg::Auth("chal".into())
        );
        assert_eq!(
            parse_relay(r#"["EOSE","s1"]"#).unwrap(),
            RelayMsg::Eose("s1".into())
        );
        assert!(parse_relay("{}").is_err());
        let r = req("s1", &[json!({"kinds": [9], "#h": ["g"]})]);
        assert_eq!(r, r##"["REQ","s1",{"#h":["g"],"kinds":[9]}]"##);
        match parse_client(&r).unwrap() {
            ClientMsg::Req { sub, filters } => {
                assert_eq!(sub, "s1");
                assert_eq!(filters.len(), 1);
            }
            m => panic!("{m:?}"),
        }
        let keys = Keys::generate();
        let a = auth_event(&keys, "wss://relay.test", "chal", 1_700_000_000);
        a.verify().unwrap();
        assert_eq!(a.kind, 22242);
        assert_eq!(a.tag("challenge"), Some("chal"));
        assert_eq!(a.tag("relay"), Some("wss://relay.test"));
    }

    #[test]
    fn filters_match() {
        let keys = Keys::generate();
        let ev = Unsigned::new(9, "hi", 100).tag(&["h", "g1"]).sign(&keys);
        assert!(matches(&json!({"kinds": [9], "#h": ["g1"]}), &ev));
        assert!(!matches(&json!({"kinds": [7], "#h": ["g1"]}), &ev));
        assert!(!matches(&json!({"#h": ["g2"]}), &ev));
        assert!(!matches(&json!({"#h": []}), &ev));
        assert!(matches(&json!({"authors": [ev.pubkey], "since": 100}), &ev));
        assert!(!matches(&json!({"since": 101}), &ev));
        assert!(matches(&json!({"ids": [ev.id]}), &ev));
    }
}
