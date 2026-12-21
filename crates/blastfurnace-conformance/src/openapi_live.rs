// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A light live check of a server against the OpenAPI description: it
//! signs up (with a fresh test server's setup token, as its admin),
//! then calls a sample of the described `GET` routes that need no path
//! or required query parameter, the core routes first, and checks that
//!
//! - a route described as needing a sign-in answers 401 without one, and
//!   one described as `public` doesn't;
//! - with a sign-in it answers 200 with JSON (or a JSON `{error}` 4xx, as
//!   a route of a feature that is off does), never 5xx;
//! - every answer field the description gives a type for has that type.
//!
//! `tests/openapi.rs` runs it against the reference server in process;
//! `blastfurnace-conformance --server URL --openapi-live SPEC` against any
//! test server.

use crate::openapi::CORE_PREFIXES;
use anyhow::{bail, Context, Result};
use blastfurnace_proto::DeviceKey;
use serde_json::{json, Value};
use std::time::Duration;

/// Routes left out: they wait (long-polls), reach out to other hosts or
/// stream.
const SKIP: &[&str] = &[
    "/v1/resolve",
    "/v1/unfurl",
    "/v1/stream",
    "/v1/events/stream",
    "/mcp",
];

/// What the live check found.
#[derive(Debug, Default)]
pub struct Outcome {
    /// `GET /path: what` for each route checked.
    pub checked: Vec<String>,
    /// Routes that answered with a JSON error (a feature that is off).
    pub unavailable: Vec<String>,
    /// What didn't match the description.
    pub problems: Vec<String>,
}

fn sample(spec: &Value, limit: usize) -> Vec<(String, String)> {
    let mut core = Vec::new();
    let mut rest = Vec::new();
    let Some(paths) = spec["paths"].as_object() else {
        return vec![];
    };
    for (path, ops) in paths {
        let op = &ops["get"];
        if !op.is_object() || path.contains('{') || SKIP.iter().any(|s| path.starts_with(s)) {
            continue;
        }
        let auth = op["x-blastfurnace-auth"].as_str().unwrap_or("public");
        if !matches!(auth, "public" | "bearer" | "admin") {
            continue;
        }
        if op["responses"]["200"]["content"]["application/json"].is_null() {
            continue;
        }
        let needs_query = op["parameters"]
            .as_array()
            .is_some_and(|a| a.iter().any(|p| p["required"] == true));
        if needs_query {
            continue;
        }
        let item = (path.clone(), auth.to_string());
        if CORE_PREFIXES.iter().any(|p| path.starts_with(p)) {
            core.push(item);
        } else {
            rest.push(item);
        }
    }
    // The rest a few from each area in turn, so the sample spans them.
    let area = |p: &str| {
        p.split('/')
            .filter(|s| !s.is_empty())
            .take(2)
            .collect::<Vec<_>>()
            .join("/")
    };
    let mut areas: std::collections::BTreeMap<String, Vec<(String, String)>> = Default::default();
    for item in rest {
        areas.entry(area(&item.0)).or_default().push(item);
    }
    let mut round = 0;
    while core.len() < limit && areas.values().any(|v| v.len() > round) {
        for v in areas.values() {
            if let Some(item) = v.get(round) {
                core.push(item.clone());
            }
        }
        round += 1;
    }
    core.truncate(limit);
    core
}

fn type_ok(t: &str, v: &Value) -> bool {
    match t {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        _ => true,
    }
}

/// Checks up to `limit` routes of `spec` on the server at `base`.
/// `setup_token`: a fresh server's (see `Options::setup_token`).
pub fn check(base: &str, spec: &Value, limit: usize, setup_token: Option<&str>) -> Result<Outcome> {
    let base = base.trim_end_matches('/');
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let get = |path: &str, token: Option<&str>| -> Result<(u16, String)> {
        let mut r = http.get(format!("{base}{path}"));
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        let resp = r.send().with_context(|| format!("GET {path}: no answer"))?;
        Ok((resp.status().as_u16(), resp.text().unwrap_or_default()))
    };
    let key = DeviceKey::generate();
    let n = blastfurnace_proto::new_id("x");
    let reg = http
        .post(format!("{base}/v1/register"))
        .json(&json!({
            "handle": format!("oa-{}", &n[2..14]),
            "name": "OpenAPI check",
            "password": format!("oa-{}", &n[2..]),
            "device": {"public": key.public().to_b64(), "name": "blastfurnace-conformance"},
            "setup_token": setup_token,
        }))
        .send()?;
    let status = reg.status();
    let reg: Value = reg.json().unwrap_or(Value::Null);
    let Some(token) = reg["token"].as_str().map(str::to_string) else {
        bail!("couldn't sign up on {base} ({status}): the live check needs a test server with open registration");
    };
    let mut out = Outcome::default();
    for (path, auth) in sample(spec, limit) {
        let at = format!("GET {path}");
        let (anon, _) = get(&path, None)?;
        if auth != "public" && anon != 401 {
            out.problems.push(format!(
                "{at}: described as {auth} but answered {anon} without a sign-in"
            ));
        }
        if auth == "public" && anon == 401 {
            out.problems.push(format!(
                "{at}: described as public but answered 401 without a sign-in"
            ));
        }
        let (code, text) = get(&path, Some(&token))?;
        let body: Option<Value> = serde_json::from_str(&text).ok();
        if code >= 500 {
            out.problems.push(format!("{at}: answered {code}"));
            continue;
        }
        let Some(body) = body else {
            out.problems.push(format!(
                "{at}: answered {code} with something that isn't JSON"
            ));
            continue;
        };
        if code != 200 {
            if body["error"].is_string() {
                out.unavailable.push(format!(
                    "{at}: {code} {}",
                    body["error"].as_str().unwrap_or("")
                ));
            } else {
                out.problems
                    .push(format!("{at}: answered {code} without an error message"));
            }
            continue;
        }
        let schema = &spec["paths"][&path]["get"]["responses"]["200"]["content"]
            ["application/json"]["schema"];
        if let (Some(props), Some(obj)) = (schema["properties"].as_object(), body.as_object()) {
            for (k, s) in props {
                if let (Some(t), Some(v)) = (s["type"].as_str(), obj.get(k)) {
                    if !type_ok(t, v) && !v.is_null() {
                        out.problems
                            .push(format!("{at}: `{k}` should be {t}, got {v}"));
                    }
                }
            }
        }
        out.checked.push(format!("{at} ({auth})"));
    }
    Ok(out)
}
