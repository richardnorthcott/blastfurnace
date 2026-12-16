// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! C ABI for the Blastfurnace client core.
//!
//! The Swift app calls `blastfurnace_call(handle, "{\"action\": …}")` and gets the
//! JSON envelope back (`{"ok": true, "result": …}`), the same surface as the
//! CLI. Calls are thread-safe; a long-poll `sync` doesn't block other calls.

use blastfurnace_client::Client;
use std::ffi::{c_char, CStr, CString};
use std::path::Path;

pub struct BlastfurnaceHandle {
    client: Client,
}

fn to_c(s: String) -> *mut c_char {
    CString::new(s.replace('\0', ""))
        .unwrap_or_default()
        .into_raw()
}

fn read_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller passes a valid NUL-terminated string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Open the library in `data_dir` with a 256-bit key given as 64 hex digits.
/// Returns null on failure and stores an error (free with `blastfurnace_string_free`)
/// in `error_out` if it is not null. Errors starting "locked:" mean a wrong key.
///
/// # Safety
/// Pointers must be valid NUL-terminated UTF-8 strings; `error_out` null or writable.
#[no_mangle]
pub unsafe extern "C" fn blastfurnace_open(
    data_dir: *const c_char,
    key_hex: *const c_char,
    error_out: *mut *mut c_char,
) -> *mut BlastfurnaceHandle {
    let result = (|| -> Result<Client, String> {
        let dir = read_str(data_dir).ok_or("data_dir is not valid UTF-8")?;
        let hex = read_str(key_hex).ok_or("key is not valid UTF-8")?;
        let mut key = zeroize::Zeroizing::new([0u8; 32]);
        if hex.len() != 64 {
            return Err("the key must be 64 hex digits".into());
        }
        for i in 0..32 {
            key[i] =
                u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| "the key is not hex")?;
        }
        Client::open(Path::new(dir), &key).map_err(|e| e.to_string())
    })();
    match result {
        Ok(client) => Box::into_raw(Box::new(BlastfurnaceHandle { client })),
        Err(e) => {
            if !error_out.is_null() {
                *error_out = to_c(e);
            }
            std::ptr::null_mut()
        }
    }
}

/// Run one JSON action; returns the JSON envelope. Free it with `blastfurnace_string_free`.
///
/// # Safety
/// `handle` from `blastfurnace_open`; `request` a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn blastfurnace_call(
    handle: *const BlastfurnaceHandle,
    request: *const c_char,
) -> *mut c_char {
    if handle.is_null() {
        return to_c(r#"{"ok":false,"error":"library is not open","code":"invalid"}"#.into());
    }
    let req = read_str(request).unwrap_or("");
    let h = &*handle;
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h.client.call_json(req)))
        .unwrap_or_else(|_| r#"{"ok":false,"error":"internal error","code":"invalid"}"#.into());
    to_c(out)
}

/// Opens the second lock after the app has checked Touch ID. Returns 1 on
/// success. Only the app calls this; it isn't reachable as an action.
///
/// # Safety
/// `handle` from `blastfurnace_open`.
#[no_mangle]
pub unsafe extern "C" fn blastfurnace_unlock_biometric(handle: *const BlastfurnaceHandle) -> i32 {
    if handle.is_null() {
        return 0;
    }
    i32::from((*handle).client.unlock_biometric().is_ok())
}

/// A new random 256-bit key as 64 hex digits, for a new library.
#[no_mangle]
pub extern "C" fn blastfurnace_new_key() -> *mut c_char {
    use std::fmt::Write;
    let key = blastfurnace_proto::random_key();
    let mut out = String::with_capacity(64);
    for b in key.iter() {
        let _ = write!(out, "{b:02x}");
    }
    to_c(out)
}

/// # Safety
/// `s` from this library, or null.
#[no_mangle]
pub unsafe extern "C" fn blastfurnace_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

/// # Safety
/// `handle` from `blastfurnace_open`, or null; not used afterwards.
#[no_mangle]
pub unsafe extern "C" fn blastfurnace_close(handle: *mut BlastfurnaceHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}
