// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Checks of features added after the first draft: file attachments,
//! Forge Floor, encrypted spaces, team skills, and the status routes of
//! the hub client, Weld and T3 Code. Each runs only when the server
//! advertises its feature, and needs nothing outside the server.

use super::*;
use blastfurnace_proto::{canonical, FileRef, RunState};
use sha2::{Digest, Sha256};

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
