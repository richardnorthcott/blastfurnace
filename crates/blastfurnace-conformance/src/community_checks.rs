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
        "9.5",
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
        "9.5",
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
        "9.5",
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
        "9.5",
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
        "8.8",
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
        "8.8",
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
        "8.8",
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
    interaction(c);
    join(c);
}

/// A poll app registered by B and installed by A in a new space of A's,
/// with one command invoked and handed to the app.
fn interaction(c: &mut Ctx) {
    c.check(
        "apps.interaction",
        "9.5",
        "An interaction token reaches only its own interaction, and only while it can be answered",
        Some("apps.commands"),
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let mut m = manifest();
            let handle = format!("cf-{}-bot", &new_id("x")[2..12]);
            m["handle"] = json!(handle);
            let app = c
                .http
                .post("/v1/apps", Some(&b.token), &json!({"manifest": m}))?
                .ok()?;
            let id = app["app"]["id"]
                .as_str()
                .context("the answer has the app")?
                .to_string();
            let bot = app["app"]["account"]
                .as_str()
                .context("the app has a bot account")?
                .to_string();
            let atok = app["token"]
                .as_str()
                .context("the answer has the app token")?
                .to_string();
            ensure!(atok.starts_with("bfapp_"), "app tokens start bfapp_");
            if app["app"]["state"] != "active" {
                return Err(skip("new apps wait for a server admin's approval here"));
            }
            let space = new_id("s");
            c.accept(&a, &a.ev(&space, space_op(SpaceKind::Closed)), "a space")?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&bot, Role::Agent)),
                "adding the app's bot",
            )?;
            c.http
                .post(
                    &format!("/v1/apps/{id}/installs"),
                    Some(&b.token),
                    &json!({"space": space}),
                )?
                .error(&[403, 404])?;
            c.http
                .post(
                    &format!("/v1/apps/{id}/installs"),
                    Some(&a.token),
                    &json!({"space": space}),
                )?
                .ok()?;
            let post = new_id("p");
            c.accept(
                &a,
                &a.ev(&space, post_op(&post, "Commands", None)),
                "a post",
            )?;
            let run = c
                .http
                .post(
                    "/v1/apps/invoke",
                    Some(&a.token),
                    &json!({"post": post, "text": format!("/{}:echo hello", handle)}),
                )?
                .ok()?;
            let inv = run["invocation"]
                .as_str()
                .context("the answer names the invocation")?
                .to_string();
            let got = c
                .http
                .get("/v1/app/interactions?wait=5", Some(&atok))?
                .ok()?;
            let p = got["interactions"]
                .as_array()
                .and_then(|l| l.iter().find(|x| x["id"] == inv.as_str()))
                .context("the app is handed the invocation")?
                .clone();
            ensure!(
                p["command"]["options"]["text"] == "hello" && p["type"] == "command",
                "the payload carries the parsed command: {p}"
            );
            let itok = p["token"]
                .as_str()
                .context("the payload has a token")?
                .to_string();
            ensure!(itok.starts_with("bfin_"), "interaction tokens start bfin_");
            let v = c
                .http
                .get(&format!("/v1/interactions/{inv}"), Some(&itok))?
                .ok()?;
            ensure!(
                v.get("token").is_none_or(Value::is_null),
                "the payload read back has no token: {v}"
            );
            for path in ["/v1/app", "/v1/spaces", "/v1/app/interactions"] {
                c.http.get(path, Some(&itok))?.error(&[401, 403])?;
            }
            c.http
                .send(
                    "POST",
                    "/v1/files/uploads",
                    Some(&itok),
                    Some(b"x".to_vec()),
                    &[("content-type", "application/octet-stream")],
                )?
                .error(&[401, 403])?;
            c.http
                .get(&format!("/v1/interactions/{inv}"), Some(&a.token))?
                .error(&[401, 403])?;
            c.http
                .get(
                    &format!("/v1/interactions/{inv}"),
                    Some("bfin_not-a-real-token"),
                )?
                .error(&[401, 403])?;
            c.http
                .post(
                    &format!("/v1/interactions/{inv}/reply"),
                    Some(&itok),
                    &json!({"text": "hello", "final": true}),
                )?
                .ok()?;
            c.http
                .post(
                    &format!("/v1/interactions/{inv}/reply"),
                    Some(&itok),
                    &json!({"text": "again", "final": true}),
                )?
                .error(&[400, 409, 410])?;
            let _ = c.http.send(
                "DELETE",
                &format!("/v1/apps/{id}"),
                Some(&b.token),
                None,
                &[],
            );
            pass()
        },
    );
}

fn join(c: &mut Ctx) {
    c.check(
        "community.join",
        "8.8",
        "A join link lets another account in with the link's role; a revoked link is refused",
        Some("community"),
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let bot = c.wk["bot"]
                .as_str()
                .ok_or_else(|| skip("the server names no bot account"))?
                .to_string();
            let space = new_id("s");
            c.accept(&a, &a.ev(&space, space_op(SpaceKind::Closed)), "a space")?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&bot, Role::Admin)),
                "adding the server's bot",
            )?;
            let com = c
                .http
                .post(
                    &format!("/v1/community/{space}/enable"),
                    Some(&a.token),
                    &json!({}),
                )?
                .ok()?;
            if com["state"] != "active" {
                return Err(skip(
                    "new communities wait for a server admin's approval here",
                ));
            }
            c.http
                .post(
                    &format!("/v1/community/{space}/links"),
                    Some(&b.token),
                    &json!({"role": "guest"}),
                )?
                .error(&[403, 404])?;
            let link = c
                .http
                .post(
                    &format!("/v1/community/{space}/links"),
                    Some(&a.token),
                    &json!({"role": "guest", "max_uses": 5}),
                )?
                .ok()?;
            let code = link["code"]
                .as_str()
                .context("the link has a code")?
                .to_string();
            ensure!(
                link["space"] == space.as_str() && link["role"] == "guest" && link["uses"] == 0,
                "the link answers its space, role and uses: {link}"
            );
            ensure!(
                link["url"].as_str().is_some_and(|u| u.contains(&code)),
                "the link's url carries its code: {link}"
            );
            c.http.get(&format!("/v1/public/join/{code}"), None)?.ok()?;
            let j = c
                .http
                .post("/v1/community/join", Some(&b.token), &json!({"code": code}))?
                .ok()?;
            ensure!(
                j["space"] == space.as_str() && j["state"] == "member" && j["role"] == "guest",
                "joining answers the space, member and the link's role: {j}"
            );
            let info = c
                .http
                .get(&format!("/v1/community/{space}"), Some(&b.token))?
                .ok()?;
            ensure!(info["role"] == "guest", "the joiner is a guest: {info}");
            c.http
                .send(
                    "DELETE",
                    &format!("/v1/community/links/{code}"),
                    Some(&a.token),
                    None,
                    &[],
                )?
                .ok()?;
            c.http
                .get(&format!("/v1/public/join/{code}"), None)?
                .error(&[403, 404, 410])?;
            pass()
        },
    );
}
