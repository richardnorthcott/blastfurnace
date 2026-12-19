// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Breaking changes between two OpenAPI descriptions of the server: the
//! previous release's (`docs/reference/openapi-<version>.json`) and the
//! current one. `scripts/release.sh` runs it through
//! `blastfurnace-conformance --openapi-diff OLD NEW` before it builds.
//!
//! Breaking, for a client written against the old description:
//!
//! - a path or method removed (paths compare by shape, so renaming
//!   `{id}` to `{space}` isn't a change);
//! - a new required query parameter, or an optional one made required;
//! - a request body made required, or its content type changed;
//! - a new required request field, an optional one made required, or a
//!   request field's type changed;
//! - a response field removed or its type changed, or the answer's
//!   content type changed;
//! - auth tightened: a route that was `public` now needs a sign-in, a
//!   `bearer` route now needs `admin`, or any other change of how it is
//!   signed in to (loosening, such as `admin` to `bearer`, is fine; so
//!   is a `public` route that took a secret `token` parameter or body
//!   field, and still does, now also reading it from a header).
//!
//! Everything else (new paths, methods, optional parameters and fields,
//! new response fields) is additive and passes. Types compare only where
//! both sides give one: a loose part on either side can't break.

use serde_json::Value;
use std::collections::BTreeSet;

/// The path with its parameters' names left out: `/v1/spaces/{}/events`.
fn shape(path: &str) -> String {
    path.split('/')
        .map(|s| if s.starts_with('{') { "{}" } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

/// `schema` with a `$ref` (or a one-item `allOf` around one) followed.
fn deref<'a>(spec: &'a Value, schema: &'a Value) -> &'a Value {
    let mut s = schema;
    for _ in 0..16 {
        if let Some(r) = s.get("$ref").and_then(Value::as_str) {
            let mut at = spec;
            for part in r.trim_start_matches("#/").split('/') {
                at = &at[part];
            }
            s = at;
        } else if let Some([one]) = s.get("allOf").and_then(Value::as_array).map(Vec::as_slice) {
            s = one;
        } else {
            break;
        }
    }
    s
}

fn ty(s: &Value) -> Option<String> {
    match s.get("type")? {
        Value::String(t) => Some(t.clone()),
        other => Some(other.to_string()),
    }
}

fn required(s: &Value) -> BTreeSet<String> {
    s["required"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq)]
enum Dir {
    /// What clients send: new required parts break.
    Request,
    /// What clients read: removed parts break.
    Response,
}

/// Breaking changes between two schemas, each line prefixed with `at`.
#[allow(clippy::too_many_arguments)]
fn schema_diff(
    old_spec: &Value,
    old: &Value,
    new_spec: &Value,
    new: &Value,
    dir: Dir,
    at: &str,
    depth: u8,
    out: &mut Vec<String>,
) {
    let (o, n) = (deref(old_spec, old), deref(new_spec, new));
    if depth > 6 {
        return;
    }
    if let (Some(a), Some(b)) = (ty(o), ty(n)) {
        // A new "null" or a widened integer → number isn't a break for
        // requests; for answers any change is.
        let widened = dir == Dir::Request && a == "integer" && b == "number";
        if a != b && !widened {
            out.push(format!("{at}: type changed from {a} to {b}"));
            return;
        }
    }
    if let (Some(oa), Some(na)) = (o.get("items"), n.get("items")) {
        schema_diff(
            old_spec,
            oa,
            new_spec,
            na,
            dir,
            &format!("{at}[]"),
            depth + 1,
            out,
        );
    }
    if dir == Dir::Request {
        if let (Some(oe), Some(ne)) = (o["enum"].as_array(), n["enum"].as_array()) {
            for v in oe {
                if !ne.contains(v) {
                    out.push(format!("{at}: value {v} no longer accepted"));
                }
            }
        }
    } else if let (Some(oe), Some(ne)) = (o["enum"].as_array(), n["enum"].as_array()) {
        for v in ne {
            if !oe.contains(v) {
                out.push(format!("{at}: new value {v} that old clients don't expect"));
            }
        }
    }
    let (Some(op), Some(np)) = (
        o.get("properties").and_then(Value::as_object),
        n.get("properties").and_then(Value::as_object),
    ) else {
        return;
    };
    let (oreq, nreq) = (required(o), required(n));
    match dir {
        Dir::Request => {
            for k in &nreq {
                if !op.contains_key(k) {
                    out.push(format!("{at}: new required field `{k}`"));
                } else if !oreq.contains(k) {
                    out.push(format!("{at}: field `{k}` is now required"));
                }
            }
        }
        Dir::Response => {
            for k in op.keys() {
                if !np.contains_key(k) {
                    out.push(format!("{at}: field `{k}` removed"));
                }
            }
            for k in &oreq {
                if np.contains_key(k) && !nreq.contains(k) {
                    out.push(format!("{at}: field `{k}` may now be missing"));
                }
            }
        }
    }
    for (k, ov) in op {
        if let Some(nv) = np.get(k) {
            schema_diff(
                old_spec,
                ov,
                new_spec,
                nv,
                dir,
                &format!("{at}.{k}"),
                depth + 1,
                out,
            );
        }
    }
}

fn auth(op: &Value) -> &str {
    op["x-blastfurnace-auth"].as_str().unwrap_or("public")
}

/// Every breaking change from `old` to `new`, one line each, sorted.
pub fn breaking(old: &Value, new: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let empty = serde_json::Map::new();
    let new_paths: std::collections::HashMap<String, &Value> = new["paths"]
        .as_object()
        .unwrap_or(&empty)
        .iter()
        .map(|(p, v)| (shape(p), v))
        .collect();
    for (path, ops) in old["paths"].as_object().unwrap_or(&empty) {
        let Some(nops) = new_paths.get(&shape(path)) else {
            out.push(format!("{path}: removed"));
            continue;
        };
        for (method, o) in ops.as_object().unwrap_or(&empty) {
            let m = method.to_uppercase();
            let Some(n) = nops.get(method) else {
                out.push(format!("{m} {path}: removed"));
                continue;
            };
            let at = format!("{m} {path}");
            // Auth.
            let (oa, na) = (auth(o), auth(n));
            // A public route that took a secret as a `token` parameter and
            // still does (now also from a header) isn't tightened.
            let has_token = |spec: &Value, op: &Value| {
                let in_params = op["parameters"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p["name"] == "token"));
                let in_body = op["requestBody"]["content"].as_object().is_some_and(|c| {
                    c.values().any(|m| {
                        deref(spec, &m["schema"])["properties"]
                            .get("token")
                            .is_some()
                    })
                });
                in_params || in_body
            };
            let same_secret = oa == "public" && has_token(old, o) && has_token(new, n);
            if oa != na && na != "public" && !(oa == "admin" && na == "bearer") && !same_secret {
                out.push(format!("{at}: auth tightened from {oa} to {na}"));
            }
            // Query parameters (path ones follow the path).
            let params = |op: &Value| -> Vec<(String, bool, Value)> {
                op["parameters"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|p| p["in"] == "query")
                            .map(|p| {
                                (
                                    p["name"].as_str().unwrap_or("").to_string(),
                                    p["required"] == true,
                                    p["schema"].clone(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let op_params = params(o);
            for (name, req, schema) in params(n) {
                match op_params.iter().find(|p| p.0 == name) {
                    None if req => out.push(format!("{at}: new required query parameter `{name}`")),
                    Some(p) if req && !p.1 => {
                        out.push(format!("{at}: query parameter `{name}` is now required"))
                    }
                    Some(p) => schema_diff(
                        old,
                        &p.2,
                        new,
                        &schema,
                        Dir::Request,
                        &format!("{at} query `{name}`"),
                        0,
                        &mut out,
                    ),
                    None => {}
                }
            }
            // Request body.
            let (ob, nb) = (&o["requestBody"], &n["requestBody"]);
            if nb.is_object() {
                if nb["required"] == true && ob["required"] != true {
                    out.push(format!("{at}: request body is now required"));
                }
                if let (Some(oc), Some(nc)) = (ob["content"].as_object(), nb["content"].as_object())
                {
                    for (ct, ov) in oc {
                        match nc.get(ct) {
                            None => out.push(format!("{at}: request body no longer takes {ct}")),
                            Some(nv) => schema_diff(
                                old,
                                &ov["schema"],
                                new,
                                &nv["schema"],
                                Dir::Request,
                                &format!("{at} request"),
                                0,
                                &mut out,
                            ),
                        }
                    }
                }
            }
            // Success answer.
            let (or, nr) = (&o["responses"]["200"], &n["responses"]["200"]);
            if let Some(oc) = or["content"].as_object() {
                for (ct, ov) in oc {
                    match nr["content"].get(ct) {
                        None => out.push(format!("{at}: answer is no longer {ct}")),
                        Some(nv) => schema_diff(
                            old,
                            &ov["schema"],
                            new,
                            &nv["schema"],
                            Dir::Response,
                            &format!("{at} answer"),
                            0,
                            &mut out,
                        ),
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The parts of `a.b.c` as numbers, for comparing versions.
pub fn version_key(v: &str) -> Vec<u64> {
    v.split(['.', '-'])
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// The newest `openapi-<version>.json` in `dir` older than `current`.
pub fn previous_release(
    dir: &std::path::Path,
    current: &str,
) -> Option<(String, std::path::PathBuf)> {
    let cur = version_key(current);
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let v = name
                .strip_prefix("openapi-")?
                .strip_suffix(".json")?
                .to_string();
            (version_key(&v) < cur).then(|| (v, e.path()))
        })
        .max_by_key(|(v, _)| version_key(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(paths: Value) -> Value {
        json!({
            "paths": paths,
            "components": {"schemas": {"m.Req": {
                "type": "object",
                "properties": {"a": {"type": "string"}, "b": {"type": "integer"}},
                "required": ["a"],
            }}},
        })
    }

    fn op(auth: &str, body: Value, answer: Value) -> Value {
        json!({
            "x-blastfurnace-auth": auth,
            "requestBody": body,
            "parameters": [{"name": "limit", "in": "query", "required": false, "schema": {"type": "integer"}}],
            "responses": {"200": {"content": {"application/json": {"schema": answer}}}},
        })
    }

    fn base() -> Value {
        spec(json!({
            "/v1/x/{id}": {
                "post": op("bearer",
                    json!({"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/m.Req"}}}}),
                    json!({"type": "object", "properties": {"ok": {"type": "boolean"}, "id": {}}})),
                "get": op("public", Value::Null, json!({"type": "object"})),
            },
        }))
    }

    #[test]
    fn the_same_and_additions_pass() {
        let old = base();
        assert!(breaking(&old, &old).is_empty());
        let mut new = base();
        new["paths"]["/v1/y"] = json!({"get": op("admin", Value::Null, json!({}))});
        new["paths"]["/v1/x/{id}"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["properties"]["more"] = json!({"type": "string"});
        new["components"]["schemas"]["m.Req"]["properties"]["c"] = json!({"type": "string"});
        // Renaming the parameter isn't a change.
        let x = new["paths"]["/v1/x/{id}"].take();
        new["paths"]["/v1/x/{space}"] = x;
        new["paths"].as_object_mut().unwrap().remove("/v1/x/{id}");
        // Loosening auth is fine.
        new["paths"]["/v1/x/{space}"]["post"]["x-blastfurnace-auth"] = json!("public");
        assert_eq!(breaking(&old, &new), Vec::<String>::new());
    }

    #[test]
    fn breaking_changes_are_found() {
        let old = base();
        let mut new = base();
        let p = &mut new["paths"]["/v1/x/{id}"];
        p.as_object_mut().unwrap().remove("get");
        p["post"]["x-blastfurnace-auth"] = json!("admin");
        p["post"]["parameters"] = json!([
            {"name": "limit", "in": "query", "required": true, "schema": {"type": "integer"}},
            {"name": "since", "in": "query", "required": true, "schema": {"type": "integer"}},
        ]);
        p["post"]["responses"]["200"]["content"]["application/json"]["schema"]["properties"] =
            json!({"ok": {"type": "string"}});
        let r = &mut new["components"]["schemas"]["m.Req"];
        r["required"] = json!(["a", "b", "c"]);
        r["properties"]["c"] = json!({"type": "string"});
        r["properties"]["a"] = json!({"type": "integer"});
        assert_eq!(
            breaking(&old, &new),
            [
                "GET /v1/x/{id}: removed",
                "POST /v1/x/{id} answer.ok: type changed from boolean to string",
                "POST /v1/x/{id} answer: field `id` removed",
                "POST /v1/x/{id} request.a: type changed from string to integer",
                "POST /v1/x/{id} request: field `b` is now required",
                "POST /v1/x/{id} request: new required field `c`",
                "POST /v1/x/{id}: auth tightened from bearer to admin",
                "POST /v1/x/{id}: new required query parameter `since`",
                "POST /v1/x/{id}: query parameter `limit` is now required",
            ]
        );
        let mut gone = base();
        gone["paths"].as_object_mut().unwrap().clear();
        assert_eq!(breaking(&old, &gone), ["/v1/x/{id}: removed"]);
    }

    #[test]
    fn a_secret_token_read_from_a_header_too_isnt_tightened() {
        let old = base();
        let mut new = base();
        let get = &mut new["paths"]["/v1/x/{id}"]["get"];
        get["x-blastfurnace-auth"] = json!("counter-token");
        assert_eq!(
            breaking(&old, &new),
            ["GET /v1/x/{id}: auth tightened from public to counter-token"]
        );
        let token = json!([{"name": "token", "in": "query", "required": false, "schema": {"type": "string"}}]);
        let mut old = old;
        old["paths"]["/v1/x/{id}"]["get"]["parameters"] = token.clone();
        new["paths"]["/v1/x/{id}"]["get"]["parameters"] = token;
        assert!(breaking(&old, &new).is_empty());
    }

    #[test]
    fn previous_release_is_the_newest_older_one() {
        let d = tempfile::tempdir().unwrap();
        for v in ["0.5.0", "0.10.0", "0.9.1", "1.0.0"] {
            std::fs::write(d.path().join(format!("openapi-{v}.json")), "{}").unwrap();
        }
        std::fs::write(d.path().join("openapi.json"), "{}").unwrap();
        assert_eq!(previous_release(d.path(), "0.10.0").unwrap().0, "0.9.1");
        assert_eq!(previous_release(d.path(), "1.0.0").unwrap().0, "0.10.0");
        assert!(previous_release(d.path(), "0.5.0").is_none());
    }
}
