// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Checks of community spaces, the directories and bot apps (features
//! `community`, `community.directory`, `community.templates`, `apps`,
//! `apps.commands`). A fork of a community runs on a server like any
//! other: these are what make it a conforming one, so the same clients
//! and the same apps work with it.

use super::*;

fn manifest() -> Value {
    json!({
        "name": "Conformance Bot", "description": "Checks manifests",
        "delivery": {"mode": "poll"},
        "scopes": ["commands"],
        "commands": [{"name": "echo", "description": "Says it back",
                      "options": [{"name": "text", "type": "string", "required": true},
                                  {"name": "times", "type": "int"},
                                  {"name": "tone", "type": "choice", "choices": [{"name": "Loud", "value": "loud"}]}]}]
    })
}

pub(super) fn checks(c: &mut Ctx) {
    c.check(
        "apps.manifest",
        "8.20",
        "POST /v1/apps/manifest/check takes a valid manifest and refuses a built-in command name",
        Some("apps"),
        |c| {
            let v = c
                .http
                .post(
                    "/v1/apps/manifest/check",
                    None,
                    &json!({"manifest": manifest()}),
                )?
                .ok()?;
            let d = v["digest"].as_str().unwrap_or("");
            ensure!(
                d.len() == 64 && d.chars().all(|x| x.is_ascii_hexdigit()),
                "digest is the SHA-256 of the canonical manifest: {v}"
            );
            ensure!(
                v["handle"] == "conformance-bot",
                "the default handle comes from the name: {v}"
            );
            let mut bad = manifest();
            bad["commands"][0]["name"] = json!("help");
            c.http
                .post("/v1/apps/manifest/check", None, &json!({"manifest": bad}))?
                .error(&[400, 422])?;
            let mut bad = manifest();
            bad["commands"][0]["options"][0]["type"] = json!("colour");
            c.http
                .post("/v1/apps/manifest/check", None, &json!({"manifest": bad}))?
                .error(&[400, 422])?;
            pass()
        },
    );
    c.check(
        "apps.commands",
        "8.20",
        "GET /v1/spaces/{space}/commands lists the built-ins and apps' commands to members only",
        Some("apps.commands"),
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let v = c
                .http
                .get(&format!("/v1/spaces/{space}/commands"), Some(&a.token))?
                .ok()?;
            ensure!(
                v["builtins"]
                    .as_array()
                    .is_some_and(|b| b.iter().any(|x| x == "help")),
                "builtins lists the reserved names: {v}"
            );
            ensure!(v["commands"].is_array(), "commands is a list: {v}");
            c.http
                .get(&format!("/v1/spaces/{space}/commands"), None)?
                .error(&[401])?;
            pass()
        },
    );
    c.check(
        "apps.tokens",
        "8.20",
        "App routes need an app token, and app tokens reach nothing else",
        Some("apps"),
        |c| {
            c.http.get("/v1/app", None)?.error(&[401])?;
            c.http
                .get("/v1/app/interactions", Some("bfapp_not-a-real-token"))?
                .error(&[401])?;
            c.http
                .get("/v1/spaces", Some("bfapp_not-a-real-token"))?
                .error(&[401, 403])?;
            c.http
                .post(
                    "/v1/interactions/in_missing/reply",
                    Some("bfin_not-a-real-token"),
                    &json!({"text": "x"}),
                )?
                .error(&[401, 404, 410])?;
            pass()
        },
    );
    c.check(
        "apps.directory",
        "8.20",
        "GET /v1/public/apps lists listed apps with portable manifests",
        Some("community.directory"),
        |c| {
            let v = c.http.get("/v1/public/apps", None)?.ok()?;
            let apps = v["apps"].as_array().context("apps is a list")?;
            for a in apps {
                ensure!(
                    a["manifest"].is_object() && a["handle"].is_string(),
                    "each app has a handle and manifest: {a}"
                );
            }
            pass()
        },
    );
    c.check(
        "community.directory",
        "8.21",
        "GET /v1/public/communities and /v1/public/directory list communities with categories, for anyone",
        Some("community.directory"),
        |c| {
            let v = c.http.get("/v1/public/communities?q=zzzz-no-such-community", None)?.ok()?;
            ensure!(v["communities"] == json!([]), "a search with no match is empty: {v}");
            ensure!(
                v["categories"].as_array().is_some_and(|x| x.iter().any(|c| c == "other")),
                "categories lists the directory's categories: {v}"
            );
            let d = c.http.get("/v1/public/directory", None)?.ok()?;
            ensure!(d["communities"].is_array() && d["servers"].is_array(), "the directory answers communities and servers: {d}");
            pass()
        },
    );
    c.check(
        "community.join_link",
        "8.21",
        "An unknown join code is 404, as JSON and as the join page",
        Some("community"),
        |c| {
            c.http
                .get("/v1/public/join/jdoesnotexist", None)?
                .error(&[404])?;
            let r = c.http.get("/join/jdoesnotexist", None)?;
            ensure!(
                r.status == 404,
                "the join page for an unknown code is 404, got {}",
                r.status
            );
            c.http
                .post(
                    "/v1/community/join",
                    None,
                    &json!({"code": "jdoesnotexist"}),
                )?
                .error(&[401])?;
            pass()
        },
    );
    c.check(
        "community.templates",
        "8.21",
        "GET /v1/public/community-templates offers templates the check route accepts",
        Some("community.templates"),
        |c| {
            let v = c.http.get("/v1/public/community-templates", None)?.ok()?;
            let ts = v["templates"].as_array().context("templates is a list")?;
            ensure!(!ts.is_empty(), "a server offers at least one template");
            for t in ts {
                c.http
                    .post("/v1/community/templates/check", None, &json!({"template": t}))?
                    .ok()?;
            }
            c.http
                .post(
                    "/v1/community/templates/check",
                    None,
                    &json!({"template": {"name": "x", "settings": {"notify_url": "https://example.com/"}}}),
                )?
                .error(&[400, 422])?;
            pass()
        },
    );
}
