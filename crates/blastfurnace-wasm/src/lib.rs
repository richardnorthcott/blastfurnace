// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Device keys and event signing for the web client.
//!
//! A browser is a device like any other: it makes its own hybrid
//! Ed25519 + ML-DSA-65 key, keeps the secret half in the browser, and signs
//! every event it sends. The server only ever sees the public half, so
//! posts from the web are as provably the author's as posts from the apps.
//!
//! The module has a plain C ABI and no JavaScript glue generator: the page
//! calls `bf_alloc`, writes a JSON request into the module's memory, calls
//! `bf_call` and reads the JSON answer (see `web/bf.js`). Requests:
//!
//! - `{"fn": "generate"}` → `{secret, public, device}`: a new key. `secret`
//!   is base64 of the 64 secret bytes; keep it, never send it.
//! - `{"fn": "public", secret}` → `{public, device}`.
//! - `{"fn": "sign", secret, event: {space, author, ts, op}}` → the signed
//!   event, ready for `POST /v1/events`. The op is checked first.
//! - `{"fn": "new_id", prefix}` → `{id}`: a fresh post or comment id.
//!
//! Errors come back as `{"error": "..."}`.

use anyhow::{anyhow, Result};
use base64::Engine;
use blastfurnace_proto::{DeviceKey, Event, Op, PROTOCOL_VERSION};
use serde_json::{json, Value};
use zeroize::Zeroizing;

fn key_from(req: &Value) -> Result<DeviceKey> {
    let b = Zeroizing::new(
        base64::engine::general_purpose::STANDARD.decode(
            req["secret"]
                .as_str()
                .ok_or_else(|| anyhow!("secret missing"))?,
        )?,
    );
    DeviceKey::from_secret_bytes(&b)
}

/// Handles one request. Exposed for tests; the browser goes through `bf_call`.
pub fn call(req: &Value) -> Result<Value> {
    match req["fn"].as_str().unwrap_or("") {
        "generate" => {
            let k = DeviceKey::generate();
            let p = k.public();
            let secret = base64::engine::general_purpose::STANDARD.encode(&*k.to_secret_bytes());
            Ok(json!({ "secret": secret, "public": p.to_b64(), "device": p.id() }))
        }
        "public" => {
            let p = key_from(req)?.public();
            Ok(json!({ "public": p.to_b64(), "device": p.id() }))
        }
        "sign" => {
            let k = key_from(req)?;
            let e = &req["event"];
            let op: Op = serde_json::from_value(e["op"].clone())?;
            op.validate()?;
            let event = Event {
                v: PROTOCOL_VERSION,
                space: e["space"]
                    .as_str()
                    .ok_or_else(|| anyhow!("space missing"))?
                    .into(),
                author: e["author"]
                    .as_str()
                    .ok_or_else(|| anyhow!("author missing"))?
                    .into(),
                device: k.public().id(),
                ts: e["ts"].as_i64().ok_or_else(|| anyhow!("ts missing"))?,
                op,
                e2ee: None,
            };
            Ok(serde_json::to_value(event.sign(&k))?)
        }
        "new_id" => {
            let prefix = req["prefix"].as_str().unwrap_or("x");
            anyhow::ensure!(matches!(prefix, "p" | "c" | "s" | "t"), "unknown id prefix");
            Ok(json!({ "id": blastfurnace_proto::new_id(prefix) }))
        }
        other => Err(anyhow!("unknown fn {other:?}")),
    }
}

/// The last answer, kept until the next call so the page can read it.
static mut OUT: Vec<u8> = Vec::new();

/// Memory for a request of `len` bytes.
#[no_mangle]
pub extern "C" fn bf_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// Runs the JSON request at `ptr..ptr+len` (which it frees) and returns the
/// answer's address; `bf_out_len` gives its length.
///
/// # Safety
/// `ptr` must come from `bf_alloc(len)` and hold `len` written bytes.
#[no_mangle]
pub unsafe extern "C" fn bf_call(ptr: *mut u8, len: usize) -> *const u8 {
    let input = Zeroizing::new(Vec::from_raw_parts(ptr, len, len));
    let out = match serde_json::from_slice::<Value>(&input)
        .map_err(Into::into)
        .and_then(|r| call(&r))
    {
        Ok(v) => v,
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    let out = serde_json::to_vec(&out).unwrap_or_default();
    #[allow(static_mut_refs)]
    {
        zeroize::Zeroize::zeroize(&mut OUT);
        OUT = out;
        OUT.as_ptr()
    }
}

/// Length of the last answer.
#[no_mangle]
pub extern "C" fn bf_out_len() -> usize {
    #[allow(static_mut_refs)]
    unsafe {
        OUT.len()
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod rng {
    #[link(wasm_import_module = "env")]
    extern "C" {
        /// Supplied by the page: fills `len` bytes at `ptr` from
        /// `crypto.getRandomValues`.
        fn random_fill(ptr: *mut u8, len: usize);
    }

    fn fill(dest: &mut [u8]) {
        // getRandomValues takes at most 65536 bytes at a time.
        for chunk in dest.chunks_mut(65536) {
            unsafe { random_fill(chunk.as_mut_ptr(), chunk.len()) }
        }
    }

    fn fill02(dest: &mut [u8]) -> Result<(), getrandom02::Error> {
        fill(dest);
        Ok(())
    }
    getrandom02::register_custom_getrandom!(fill02);

    /// getrandom 0.3 and later, with `--cfg getrandom_backend="custom"`.
    #[no_mangle]
    unsafe extern "Rust" fn __getrandom_v03_custom(dest: *mut u8, len: usize) -> Result<(), ()> {
        fill(core::slice::from_raw_parts_mut(dest, len));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_events_the_server_accepts() {
        let k = call(&json!({"fn": "generate"})).unwrap();
        let p = call(&json!({"fn": "public", "secret": k["secret"]})).unwrap();
        assert_eq!(p["device"], k["device"]);
        let signed = call(&json!({"fn": "sign", "secret": k["secret"], "event": {
            "space": "s_abc", "author": "a_xyz", "ts": 1,
            "op": {"kind": "react", "target": "p_1", "emoji": "👍", "on": true}}}))
        .unwrap();
        let s: blastfurnace_proto::Signed = serde_json::from_value(signed).unwrap();
        let public =
            blastfurnace_proto::PublicDeviceKey::from_b64(k["public"].as_str().unwrap()).unwrap();
        s.verify(&public).unwrap();
        // A bad op is refused before signing.
        let bad = call(&json!({"fn": "sign", "secret": k["secret"], "event": {
            "space": "s_abc", "author": "a_xyz", "ts": 1,
            "op": {"kind": "post_create", "post": "p_1", "title": "", "body": "", "post_type": "discussion", "no_bump": false}}}));
        assert!(bad.is_err());
    }
}
