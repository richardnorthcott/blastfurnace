// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Canonical JSON: object keys sorted by their UTF-8 bytes, no whitespace,
//! strings escaped as serde_json does. Events carry only integers, strings,
//! booleans, arrays and objects, so this is stable across implementations.
//!
//! This is **not** RFC 8785 (JCS): JCS sorts keys by UTF-16 code units, this
//! by UTF-8 bytes. The two differ only for keys that mix characters above
//! U+FFFF with characters from U+E000 to U+FFFF. The order is fixed by the
//! protocol (spec §2.2); changing it would break every existing signature.

use serde_json::Value;

pub fn to_vec(v: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    write(v, &mut out);
    out
}

fn write(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.extend_from_slice(serde_json::to_string(k).expect("string").as_bytes());
                out.push(b':');
                write(&map[k], out);
            }
            out.push(b'}');
        }
        Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(x, out);
            }
            out.push(b']');
        }
        other => out.extend_from_slice(other.to_string().as_bytes()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sorted_and_compact() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"b": 1, "a": {"z": [1, "x"], "c": true}}"#).unwrap();
        assert_eq!(super::to_vec(&v), br#"{"a":{"c":true,"z":[1,"x"]},"b":1}"#);
    }
}
