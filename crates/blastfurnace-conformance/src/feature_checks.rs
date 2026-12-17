// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Checks of features added after the first draft: file attachments,
//! Forge Floor, encrypted spaces, team skills, card links, integration
//! tokens and REST writes, space hooks, project mail, and the status
//! routes of the hub client, Weld and T3 Code. Each runs only when the server
//! advertises its feature, and needs nothing outside the server.

use super::*;
use blastfurnace_proto::{canonical, FileRef, RunState};
use sha2::{Digest, Sha256};

fn hmac_hex(key: &[u8], msg: &[u8]) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    m.update(msg);
    hex::encode(m.finalize().into_bytes())
}

fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Uploads `content` in pieces of `piece` bytes and finishes it with
/// `sha256`; answers the finish response.
fn upload(c: &Ctx, u: &User, content: &[u8], piece: usize, name: &str, mime: &str) -> Result<Resp> {
    let raw = [("content-type", "application/octet-stream")];
    let mut parts = content.chunks(piece.max(1));
    let first = parts.next().unwrap_or_default().to_vec();
    let r = c
        .http
        .send(
            "POST",
            "/v1/files/uploads",
            Some(&u.token),
            Some(first.clone()),
            &raw,
        )?
        .ok()?;
    let id = r["upload"]
        .as_str()
        .context("the first piece answers upload")?
        .to_string();
    ensure!(
        r["size"] == first.len() as u64,
        "size is the bytes received so far: {r}"
    );
    let mut sent = first.len();
    for p in parts {
        let r = c
            .http
            .send(
                "POST",
                &format!("/v1/files/uploads/{id}?offset={sent}"),
                Some(&u.token),
                Some(p.to_vec()),
                &raw,
            )?
            .ok()?;
        sent += p.len();
        ensure!(r["size"] == sent as u64, "size after a piece: {r}");
    }
    c.http.post(
        &format!("/v1/files/uploads/{id}/finish"),
        Some(&u.token),
        &json!({"sha256": sha256_hex(content), "name": name, "mime": mime}),
    )
}

pub(super) fn checks(c: &mut Ctx) {
    attachments(c);
    floor(c);
    e2ee(c);
    skills(c);
    status_routes(c);
    card_links(c);
    integrations(c);
    space_hooks(c);
    mail(c);
}

fn attachments(c: &mut Ctx) {
    const F: Option<&str> = Some("files.attachments");
    let content: Vec<u8> = b"Blastfurnace conformance file, line one.\n"
        .iter()
        .copied()
        .cycle()
        .take(3000)
        .collect();
    let mut file: Option<FileRef> = None;
    c.check(
        "files.upload",
        "8.8",
        "A file uploaded in pieces finishes with its hash; a wrong hash is refused",
        F,
        |c| {
            let a = c.a()?;
            let f = upload(c, &a, &content, 1000, "notes.txt", "text/plain")?.ok()?;
            let f: FileRef = serde_json::from_value(f["file"].clone())
                .context("the finish answers {file}, a file reference")?;
            f.validate()?;
            ensure!(f.id.starts_with("f_"), "file ids start with f_");
            ensure!(f.sha256 == sha256_hex(&content), "sha256 is the content's");
            ensure!(f.size == content.len() as u64, "size is the content's");
            file = Some(f);
            // The same piece sent again is taken once.
            let raw = [("content-type", "application/octet-stream")];
            let r = c
                .http
                .send(
                    "POST",
                    "/v1/files/uploads",
                    Some(&a.token),
                    Some(b"0123456789".to_vec()),
                    &raw,
                )?
                .ok()?;
            let id = r["upload"].as_str().context("upload")?.to_string();
            let again = c
                .http
                .send(
                    "POST",
                    &format!("/v1/files/uploads/{id}?offset=0"),
                    Some(&a.token),
                    Some(b"0123456789".to_vec()),
                    &raw,
                )?
                .ok()?;
            ensure!(
                again["size"] == 10,
                "a piece sent again is taken once: {again}"
            );
            c.http
                .post(
                    &format!("/v1/files/uploads/{id}/finish"),
                    Some(&a.token),
                    &json!({"sha256": "0".repeat(64), "name": "wrong.txt"}),
                )?
                .error(&[400, 409, 422])?;
            pass()
        },
    );
    c.check(
        "files.upload-single",
        "8.8",
        "Version 2: a file uploads in one request, checked against the hash given",
        F,
        |c| {
            if !c
                .caps
                .as_ref()
                .is_some_and(|k| k.has("files.attachments", 2))
            {
                return Err(skip("needs files.attachments version 2"));
            }
            let a = c.a()?;
            let one = b"One request is enough for a small file.\n";
            let raw = [("content-type", "application/octet-stream")];
            let v = c
                .http
                .send(
                    "POST",
                    &format!(
                        "/v1/files/uploads?name=one.txt&mime=text/plain&sha256={}",
                        sha256_hex(one)
                    ),
                    Some(&a.token),
                    Some(one.to_vec()),
                    &raw,
                )?
                .ok()?;
            let f: FileRef = serde_json::from_value(v["file"].clone())
                .context("the answer has {file}, a file reference")?;
            f.validate()?;
            ensure!(f.sha256 == sha256_hex(one), "sha256 is the content's");
            ensure!(f.size == one.len() as u64, "size is the content's");
            ensure!(
                v["url"]
                    .as_str()
                    .is_some_and(|u| u.ends_with(&format!("/v1/files/{}", f.id))),
                "url names the file: {v}"
            );
            c.http
                .send(
                    "POST",
                    &format!(
                        "/v1/files/uploads?name=two.txt&mime=text/plain&sha256={}",
                        "0".repeat(64)
                    ),
                    Some(&a.token),
                    Some(one.to_vec()),
                    &raw,
                )?
                .error(&[400, 409, 422])?;
            pass()
        },
    );
    c.check(
        "files.attach",
        "5.14",
        "attach names an uploaded file exactly; a different hash is refused",
        F,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let f = file.clone().ok_or_else(|| skip("needs files.upload"))?;
            let wrong = FileRef {
                sha256: sha256_hex(b"something else"),
                ..f.clone()
            };
            c.refuse_signed(
                &a,
                &a.ev(
                    &space,
                    Op::Attach {
                        target: post.clone(),
                        file: wrong,
                        on: true,
                    },
                ),
                "an attach whose hash isn't the upload's",
            )?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::Attach {
                        target: post,
                        file: f,
                        on: true,
                    },
                ),
                "attaching the uploaded file to the author's post",
            )?;
            pass()
        },
    );
    c.check(
        "files.download",
        "8.8",
        "A download has safe headers, honours one Range, and is refused to non-members",
        F,
        |c| {
            let a = c.a()?;
            let f = file.clone().ok_or_else(|| skip("needs files.upload"))?;
            let path = format!("/v1/files/{}", f.id);
            let r = c.http.get(&path, Some(&a.token))?;
            ensure!(r.status == 200, "expected 200, got {}", r.status);
            ensure!(
                r.text.as_bytes() == content.as_slice(),
                "the bytes come back"
            );
            let cd = r.header("content-disposition");
            ensure!(
                cd.starts_with("attachment"),
                "Content-Disposition: attachment, got {cd:?}"
            );
            ensure!(
                r.header("x-content-type-options") == "nosniff",
                "X-Content-Type-Options: nosniff"
            );
            ensure!(
                r.header("content-security-policy").contains("sandbox"),
                "a sandboxing Content-Security-Policy"
            );
            let part = c.http.send(
                "GET",
                &path,
                Some(&a.token),
                None,
                &[("range", "bytes=0-9")],
            )?;
            ensure!(part.status == 206, "a Range gives 206, got {}", part.status);
            ensure!(part.text.as_bytes() == &content[..10], "the range's bytes");
            ensure!(
                part.header("content-range")
                    .starts_with(&format!("bytes 0-9/{}", content.len())),
                "Content-Range, got {:?}",
                part.header("content-range")
            );
            let out = c.http.send(
                "GET",
                &path,
                Some(&a.token),
                None,
                &[("range", "bytes=100000-100010")],
            )?;
            ensure!(
                out.status == 416,
                "a range outside the file gives 416, got {}",
                out.status
            );
            let b = c.b()?;
            c.http.get(&path, Some(&b.token))?.error(&[403, 404])?;
            c.http.get(&path, None)?.error(&[401])?;
            pass()
        },
    );
    c.check(
        "files.active-types",
        "8.8",
        "A file a browser would lay out as a page is sent as application/octet-stream",
        F,
        |c| {
            let a = c.a()?;
            let html = b"<!doctype html><title>x</title><script>alert(1)</script>";
            let f = upload(c, &a, html, 4096, "page.html", "text/html")?.ok()?;
            let id = f["file"]["id"].as_str().context("file.id")?;
            let r = c.http.get(&format!("/v1/files/{id}"), Some(&a.token))?;
            ensure!(r.status == 200, "the uploader reads it, got {}", r.status);
            ensure!(
                r.header("content-type")
                    .starts_with("application/octet-stream"),
                "Content-Type is application/octet-stream, got {:?}",
                r.header("content-type")
            );
            pass()
        },
    );
}

fn floor(c: &mut Ctx) {
    const F: Option<&str> = Some("floor");
    c.check(
        "floor.runs",
        "5.10",
        "Runs are listed with their state; only who asked or a space admin controls one",
        F,
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let space = new_id("s");
            c.accept(&a, &a.ev(&space, space_op(SpaceKind::Closed)), "a space")?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&b.account, Role::Member)),
                "adding a member",
            )?;
            let post = new_id("p");
            c.accept(
                &a,
                &a.ev(&space, post_op(&post, "Run on this", None)),
                "a post",
            )?;
            let run = new_id("r");
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::RunSet {
                        run: run.clone(),
                        post,
                        request_comment: None,
                        agent: a.account.clone(),
                        state: RunState::Queued,
                        steps: vec![],
                        summary: None,
                        result_comment: None,
                        node: None,
                    },
                ),
                "a queued run",
            )?;
            let v = c
                .http
                .get(&format!("/v1/runs?space={space}"), Some(&a.token))?
                .ok()?;
            ensure!(v.get("next_before").is_some(), "the answer has next_before");
            let r = v["runs"]
                .as_array()
                .context("runs")?
                .iter()
                .find(|r| r["id"] == run.as_str())
                .context("the run is listed")?
                .clone();
            ensure!(r["state"] == "queued", "state is queued: {r}");
            ensure!(r["space"] == space.as_str(), "space");
            ensure!(r["agent"]["id"] == a.account.as_str(), "agent.id");
            ensure!(r["seq"].is_i64(), "seq");
            c.http
                .post(
                    &format!("/v1/runs/{run}/control"),
                    Some(&b.token),
                    &json!({"do": "pause"}),
                )?
                .error(&[403])?;
            let plan = c
                .http
                .post(
                    &format!("/v1/runs/{run}/control"),
                    Some(&a.token),
                    &json!({"do": "pause"}),
                )?
                .ok()?;
            ensure!(plan["state"] == "paused", "the plan pauses it: {plan}");
            let sign = plan["sign"].as_array().context("sign")?;
            ensure!(!sign.is_empty(), "there is an op to sign");
            for s in sign {
                let op: Op = serde_json::from_value(s["op"].clone())?;
                c.accept(
                    &a,
                    &a.ev(s["space"].as_str().context("space")?, op),
                    "pausing",
                )?;
            }
            // The host refuses the member's own try to start it again.
            c.refuse_signed(
                &b,
                &b.ev(
                    &space,
                    Op::RunSet {
                        run: run.clone(),
                        post: r["post"].as_str().unwrap_or_default().to_string(),
                        request_comment: None,
                        agent: a.account.clone(),
                        state: RunState::Running,
                        steps: vec![],
                        summary: None,
                        result_comment: None,
                        node: None,
                    },
                ),
                "a member restarting someone else's paused run",
            )?;
            let v = c
                .http
                .get(
                    &format!("/v1/runs?space={space}&state=paused"),
                    Some(&a.token),
                )?
                .ok()?;
            ensure!(
                v["runs"]
                    .as_array()
                    .is_some_and(|rs| rs.iter().any(|r| r["id"] == run.as_str())),
                "the paused run is listed under state=paused"
            );
            pass()
        },
    );
}

fn e2ee(c: &mut Ctx) {
    const F: Option<&str> = Some("e2ee");
    c.check(
        "e2ee.unsealed",
        "17.3",
        "In an encrypted space the host refuses an unsealed post",
        F,
        |c| {
            let a = c.a()?;
            let space = new_id("s");
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::SpaceCreate {
                        name: "Conformance (encrypted)".into(),
                        topic: String::new(),
                        space_kind: SpaceKind::Closed,
                        project: false,
                        e2ee: true,
                    },
                ),
                "an encrypted space",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op(&new_id("p"), "Not sealed", None)),
                "an unsealed post in an encrypted space",
            )?;
            pass()
        },
    );
    c.check(
        "e2ee.key-packages",
        "17.3",
        "Key packages are stocked per device and handed out once, then the last-resort one",
        F,
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let kp = |n: u8| b64(&[n; 64]);
            let up = c
                .http
                .put(
                    "/v1/e2ee/key_packages",
                    Some(&b.token),
                    &json!({"packages": [kp(1), kp(2)], "last_resort": kp(9)}),
                )?
                .ok()?;
            ensure!(up["count"] == 2, "count after uploading two: {up}");
            let st = c.http.get("/v1/e2ee/key_packages", Some(&b.token))?.ok()?;
            ensure!(st["device"] == b.device.as_str(), "device: {st}");
            ensure!(st["count"] == 2, "count: {st}");
            ensure!(st["last_resort_at"].is_i64(), "last_resort_at: {st}");
            c.http
                .put(
                    "/v1/e2ee/key_packages",
                    Some(&b.token),
                    &json!({"packages": [""]}),
                )?
                .error(&[400])?;
            let space = new_id("s");
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::SpaceCreate {
                        name: "Conformance (encrypted)".into(),
                        topic: String::new(),
                        space_kind: SpaceKind::Closed,
                        project: false,
                        e2ee: true,
                    },
                ),
                "an encrypted space",
            )?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&b.account, Role::Member)),
                "adding a member",
            )?;
            let claim = |c: &Ctx| -> Result<String> {
                let v = c
                    .http
                    .post(
                        "/v1/e2ee/claim",
                        Some(&a.token),
                        &json!({"space": space, "accounts": [b.account], "have": []}),
                    )?
                    .ok()?;
                ensure!(v["unreachable"].is_array(), "unreachable: {v}");
                let ps = v["packages"].as_array().context("packages")?;
                ensure!(
                    ps.len() == 1,
                    "one package for the member's one device: {v}"
                );
                let d = &ps[0]["device"];
                let dev = d["id"].as_str().or(d.as_str()).unwrap_or_default();
                ensure!(
                    dev == b.device,
                    "the package is for the member's device: {v}"
                );
                Ok(ps[0]["key_package"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string())
            };
            let got = [claim(c)?, claim(c)?, claim(c)?, claim(c)?];
            ensure!(
                got[0] != got[1]
                    && [kp(1), kp(2)].contains(&got[0])
                    && [kp(1), kp(2)].contains(&got[1]),
                "each one-time package is handed out once"
            );
            ensure!(
                got[2] == kp(9) && got[3] == kp(9),
                "then the last-resort one, again and again"
            );
            let st = c.http.get("/v1/e2ee/key_packages", Some(&b.token))?.ok()?;
            ensure!(st["count"] == 0, "none left: {st}");
            let (closed, _) = c.closed()?;
            c.http
                .post(
                    "/v1/e2ee/claim",
                    Some(&a.token),
                    &json!({"space": closed, "accounts": [b.account]}),
                )?
                .error(&[400])?;
            c.http
                .post(
                    "/v1/e2ee/claim",
                    Some(&b.token),
                    &json!({"space": closed, "accounts": [a.account]}),
                )?
                .error(&[403, 404])?;
            pass()
        },
    );
}

fn skills(c: &mut Ctx) {
    const F: Option<&str> = Some("skills");
    c.check(
        "skills.not-served-before-approval",
        "8.8",
        "A proposed skill has content-addressed ids, isn't served to agents, and its proposer can't approve it",
        F,
        |c| {
            let a = c.a()?;
            let agent = c.register_as("agent", true)?;
            let name = format!("cf-{}", &new_id("x")[2..14]);
            let skill_md = format!(
                "---\nname: {name}\ndescription: Checked by the conformance suite. Use never.\n---\n\nNothing to see.\n"
            );
            let v = c
                .http
                .post(
                    "/v1/skills",
                    Some(&a.token),
                    &json!({"files": {"SKILL.md": skill_md}}),
                )?
                .ok()?;
            ensure!(v["status"] == "proposed", "a new version is proposed: {v}");
            let entries = json!([{
                "executable": false,
                "path": "SKILL.md",
                "sha256": sha256_hex(skill_md.as_bytes()),
                "size": skill_md.len(),
            }]);
            let digest = format!("sha256:{}", sha256_hex(&canonical::to_vec(&entries)));
            ensure!(v["digest"] == digest.as_str(), "digest is {digest}: {v}");
            // sv_ and the first 16 bytes of SHA-256 over the label, 0x00,
            // the name, 0x00 and the digest.
            let mut h = Sha256::new();
            h.update(b"blastfurnace-skill-version-v1\0");
            h.update(name.as_bytes());
            h.update(b"\0");
            h.update(digest.as_bytes());
            let id = format!("sv_{}", hex::encode(&h.finalize()[..16]));
            let got = v["version"].as_str().context("version")?;
            ensure!(got == id, "version is {id}, got {got}");
            c.http
                .get(&format!("/v1/skills/{name}"), Some(&agent.token))?
                .error(&[403, 404])?;
            let served = c
                .http
                .get("/v1/skills?served=true", Some(&agent.token))?
                .ok()?;
            ensure!(
                !served.to_string().contains(&name),
                "the draft isn't listed for an agent"
            );
            c.http
                .post(
                    &format!("/v1/skills/{got}/review"),
                    Some(&a.token),
                    &json!({"decision": "approve", "note": "mine"}),
                )?
                .error(&[403])?;
            pass()
        },
    );
}

fn status_routes(c: &mut Ctx) {
    c.check(
        "hub.status",
        "16",
        "GET /v1/hub names the hub and its services; its admin routes are for server admins",
        Some("hub"),
        |c| {
            let b = c.b()?;
            c.http.get("/v1/hub", None)?.error(&[401])?;
            let v = c.http.get("/v1/hub", Some(&b.token))?.ok()?;
            ensure!(
                v["url"].is_string() && v["name"].is_string(),
                "url and name: {v}"
            );
            for s in [
                "directory",
                "invites",
                "relay",
                "push",
                "blocklist",
                "reports",
            ] {
                ensure!(
                    v["services"][s].is_boolean(),
                    "services.{s} is a boolean: {v}"
                );
            }
            c.http.get("/v1/admin/hub", Some(&b.token))?.error(&[403])?;
            let url = v["url"].as_str().unwrap_or_default();
            if url.is_empty() {
                return Ok(Verdict::Pass("no hub configured".into()));
            }
            ensure!(
                url.starts_with("https://") || url.starts_with("http://"),
                "url is an http(s) address: {url}"
            );
            pass()
        },
    );
    c.check(
        "weld.status",
        "15.7",
        "GET /v1/weld has its shape; admin routes are for server admins; unsigned requests are refused",
        Some("weld"),
        |c| {
            let b = c.b()?;
            let v = c.http.get("/v1/weld", Some(&b.token))?.ok()?;
            ensure!(v["admin"] == false, "admin is false for a non-admin: {v}");
            ensure!(v["company_name"].is_string(), "company_name: {v}");
            ensure!(v["domain"].is_string() || v["domain"].is_null(), "domain: {v}");
            ensure!(v["gateway"]["enabled"].is_boolean(), "gateway.enabled: {v}");
            for k in ["active", "pending_requests", "invited"] {
                ensure!(v[k].is_i64(), "{k} is a number: {v}");
            }
            c.http
                .get("/v1/admin/weld/requests", Some(&b.token))?
                .error(&[403])?;
            let wk = c.http.get("/.well-known/blastfurnace", None)?.ok()?;
            // Federation is closed by default (spec §14): with it off the
            // server-to-server routes answer 404.
            let want: &[u16] = if wk["federation"].is_object() {
                &[401]
            } else {
                &[404]
            };
            c.http
                .post(
                    "/v1/weld/company/approve",
                    None,
                    &json!({"link": format!("wl_{}", "0".repeat(24))}),
                )?
                .error(want)?;
            let want: &[u16] = if wk["weld"]["gateway"] == true {
                &[401, 403]
            } else {
                &[404]
            };
            c.http
                .post("/v1/weld/slack/events", None, &json!({"type": "url_verification", "challenge": "x"}))?
                .error(want)?;
            pass()
        },
    );
    c.check(
        "t3code.status",
        "8.8",
        "GET /v1/t3 lists only connections in the caller's spaces; unknown hooks answer 410",
        Some("t3code"),
        |c| {
            let b = c.b()?;
            let (space, _) = c.closed()?;
            c.http.get("/v1/t3", None)?.error(&[401])?;
            let v = c
                .http
                .get(&format!("/v1/t3?space={space}"), Some(&b.token))?
                .ok()?;
            ensure!(
                v.as_array().is_some_and(Vec::is_empty),
                "nothing of a space the caller isn't in: {v}"
            );
            let r = c.http.post(
                &format!("/v1/t3/hook/{}", new_id("t3")),
                None,
                &json!({"type": "verification", "challenge": "x"}),
            )?;
            r.error(&[410])?;
            pass()
        },
    );
}

fn card_links(c: &mut Ctx) {
    c.check(
        "cards.links",
        "5.13",
        "A card may link https, but not javascript:",
        Some("cards.links"),
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let with = |value: &str| Card {
                fields: vec![CardField {
                    label: "Open".into(),
                    value: value.into(),
                }],
                ..card()
            };
            c.accept(
                &a,
                &a.ev(
                    &space,
                    post_op(
                        &new_id("p"),
                        "A web link",
                        Some(with("https://example.com/x")),
                    ),
                ),
                "a card with an https link",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(
                    &space,
                    post_op(
                        &new_id("p"),
                        "A script link",
                        Some(with(" JavaScript:alert(1)")),
                    ),
                ),
                "a card with a javascript: link",
            )?;
            pass()
        },
    );
}

fn integrations(c: &mut Ctx) {
    c.check(
        "integrations.rest-writes",
        "8.9",
        "An integration token writes only in its spaces and scopes, and not after it is revoked",
        Some("rest.writes"),
        |c| {
            if !c.caps.as_ref().is_some_and(|k| k.has("integrations", 1)) {
                return Err(skip("needs integrations, for a token"));
            }
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let other = new_id("s");
            c.accept(&a, &a.ev(&other, space_op(SpaceKind::Closed)), "a second space")?;
            let v = c
                .http
                .post(
                    "/v1/integrations",
                    Some(&a.token),
                    &json!({"name": "Conformance", "spaces": [space], "scopes": ["post"]}),
                )?
                .ok()?;
            let tok = v["token"].as_str().context("token")?.to_string();
            ensure!(tok.starts_with("bfit_"), "integration tokens start bfit_");
            let id = v["integration"]["id"]
                .as_str()
                .context("integration.id")?
                .to_string();
            let w = c
                .http
                .post(
                    &format!("/v1/spaces/{space}/posts"),
                    Some(&tok),
                    &json!({"title": "From an integration", "body": "Checked by the conformance suite"}),
                )?
                .ok()?;
            ensure!(
                w["post"].as_str().is_some_and(|p| p.starts_with("p_")),
                "the answer names the post: {w}"
            );
            ensure!(w["event"].is_string(), "the answer names the event: {w}");
            let pid = w["post"].as_str().unwrap_or_default();
            let entries = c.events_since(&a, 0)?;
            ensure!(
                entries
                    .iter()
                    .any(|e| e["event"]["event"]["op"]["post"] == pid),
                "the post is an ordinary signed event in the log"
            );
            c.http
                .post(
                    &format!("/v1/spaces/{other}/posts"),
                    Some(&tok),
                    &json!({"title": "Wrong space"}),
                )?
                .error(&[403])?;
            c.http
                .post(
                    &format!("/v1/posts/{post}/comments"),
                    Some(&tok),
                    &json!({"body": "No comment scope"}),
                )?
                .error(&[403])?;
            c.http
                .post(
                    &format!("/v1/spaces/{space}/posts"),
                    Some(&a.token),
                    &json!({"title": "A person's session"}),
                )?
                .error(&[401])?;
            c.http
                .send("DELETE", &format!("/v1/integrations/{id}"), Some(&a.token), None, &[])?
                .ok()?;
            c.http
                .post(
                    &format!("/v1/spaces/{space}/posts"),
                    Some(&tok),
                    &json!({"title": "After revoking"}),
                )?
                .error(&[401])?;
            pass()
        },
    );
}

fn space_hooks(c: &mut Ctx) {
    c.check(
        "space_hooks.signature",
        "9.3",
        "A signed delivery posts; a bad signature, a stale timestamp and a replay are refused",
        Some("space_hooks"),
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let v = c
                .http
                .post(
                    "/v1/space-hooks",
                    Some(&a.token),
                    &json!({"space": space, "name": "Conformance", "kind": "post"}),
                )?
                .ok()?;
            let id = v["hook"]["id"].as_str().context("hook.id")?.to_string();
            let secret = v["secret"].as_str().context("secret")?.to_string();
            let path = format!("/v1/space-hooks/{id}");
            let deliver = |c: &Ctx, ts: i64, body: &str, sig: Option<String>| -> Result<Resp> {
                let sig = sig.unwrap_or_else(|| {
                    format!(
                        "sha256={}",
                        hmac_hex(secret.as_bytes(), format!("{ts}.{body}").as_bytes())
                    )
                });
                let ts = ts.to_string();
                c.http.send(
                    "POST",
                    &path,
                    None,
                    Some(body.as_bytes().to_vec()),
                    &[
                        ("x-blastfurnace-timestamp", ts.as_str()),
                        ("x-blastfurnace-signature", sig.as_str()),
                    ],
                )
            };
            let now = now_ms() / 1000;
            let body = json!({"title": "From a hook", "body": "Checked by the conformance suite"})
                .to_string();
            let r = deliver(c, now, &body, None)?.ok()?;
            ensure!(
                r["post"].as_str().is_some_and(|p| p.starts_with("p_")),
                "a delivery answers its post: {r}"
            );
            deliver(c, now, &body, None)?.error(&[409])?;
            let other = json!({"title": "Wrong key"}).to_string();
            let wrong = format!(
                "sha256={}",
                hmac_hex(b"not the secret", format!("{now}.{other}").as_bytes())
            );
            deliver(c, now, &other, Some(wrong))?.error(&[401])?;
            deliver(c, now, &other, Some(String::new()))?.error(&[401])?;
            let stale = json!({"title": "Too old"}).to_string();
            deliver(c, now - 3600, &stale, None)?.error(&[401])?;
            let buttons = json!({"title": "Buttons", "actions": []}).to_string();
            deliver(c, now, &buttons, None)?.error(&[400])?;
            pass()
        },
    );
}

fn mail(c: &mut Ctx) {
    c.check(
        "mail.inbound",
        "9.4",
        "The mail webhook refuses a bad signature (401) and answers accepted: false for an unknown address",
        Some("mail"),
        |c| {
            let a = c.a()?;
            let message = |to: &str| {
                format!(
                    "From: Someone <someone@example.com>\r\nTo: {to}\r\nSubject: Conformance\r\nMessage-ID: <{}@conformance.test>\r\nDate: Fri, 18 Dec 2026 10:00:00 +0000\r\n\r\nChecked by the conformance suite.\r\n",
                    &new_id("m")[2..]
                )
            };
            let raw = [("content-type", "message/rfc822")];
            let st = if c.a_admin {
                Some(c.http.get("/v1/admin/mail", Some(&a.token))?.ok()?)
            } else {
                None
            };
            let set_up = st.as_ref().is_some_and(|s| {
                s["enabled"] == true
                    && s["domain"].as_str().is_some_and(|d| !d.is_empty())
                    && s["inbound_secret_set"] == true
            });
            // On a server whose mail isn't set up, the suite (as its admin)
            // sets up a test domain and an email channel it knows the secret of.
            // Never touch an email channel someone already set up.
            let fresh = !set_up
                && c.a_admin
                && st.as_ref().is_some_and(|s| s["domain"].as_str().unwrap_or("").is_empty())
                && c
                    .http
                    .get("/v1/admin/channels", Some(&a.token))?
                    .ok()?
                    .as_array()
                    .is_some_and(|l| !l.iter().any(|k| k["kind"] == "email" && k["configured"] == true));
            let mut secret: Option<(String, String)> = None;
            if fresh {
                let s = format!("cf-{}", &new_id("x")[2..]);
                let domain = "mail.conformance.test";
                c.http
                    .put(
                        "/v1/admin/channels/email",
                        Some(&a.token),
                        &json!({"send_url": "https://relay.conformance.test/send",
                                "from": format!("blastfurnace@{domain}"),
                                "inbound_secret": s, "skip_check": true}),
                    )?
                    .ok()?;
                c.http
                    .put(
                        "/v1/admin/mail",
                        Some(&a.token),
                        &json!({"domain": domain, "enabled": true}),
                    )?
                    .ok()?;
                secret = Some((s, domain.to_string()));
            } else if !set_up {
                let m = message("nobody@example.com");
                c.http
                    .send("POST", "/v1/mail/inbound", None, Some(m.into_bytes()), &raw)?
                    .error(&[401, 404])?;
                return Ok(Verdict::Pass(
                    "mail isn't set up and the suite left it alone: only checked it refuses".into(),
                ));
            }
            let domain = secret
                .as_ref()
                .map(|s| s.1.clone())
                .or_else(|| st.as_ref().and_then(|s| s["domain"].as_str().map(str::to_string)))
                .unwrap_or_default();
            let to = format!("nobody-{}@{domain}", &new_id("x")[2..10]);
            let m = message(&to);
            let bad = format!("sha256={}", hmac_hex(b"not the secret", m.as_bytes()));
            c.http
                .send(
                    "POST",
                    "/v1/mail/inbound",
                    None,
                    Some(m.clone().into_bytes()),
                    &[("content-type", "message/rfc822"), ("x-blastfurnace-signature", &bad)],
                )?
                .error(&[401])?;
            c.http
                .send("POST", "/v1/mail/inbound", None, Some(m.clone().into_bytes()), &raw)?
                .error(&[401])?;
            let Some((s, _)) = secret else {
                return Ok(Verdict::Pass(
                    "mail was already set up; the inbound secret is unknown, so only refusals were checked".into(),
                ));
            };
            let good = format!("sha256={}", hmac_hex(s.as_bytes(), m.as_bytes()));
            let v = c
                .http
                .send(
                    "POST",
                    &format!("/v1/mail/inbound?rcpt={to}"),
                    None,
                    Some(m.into_bytes()),
                    &[("content-type", "message/rfc822"), ("x-blastfurnace-signature", &good)],
                )?
                .ok()?;
            ensure!(v["accepted"] == false, "an unknown address isn't accepted: {v}");
            ensure!(v["reason"].is_string(), "the answer has a reason: {v}");
            pass()
        },
    );
}
