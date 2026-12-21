// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Federation checks (spec §14): run when the server advertises
//! `federation` and a second server is given with `--peer`. With admin
//! accounts on both (on a fresh server set up with --setup-token, its admin),
//! the suite turns federation on with test domains when it is off, shares
//! a space from the server to the peer and checks posts travel both ways.

use super::*;
use blastfurnace_proto::{federation, httpsig};

const FEATURE: Option<&str> = Some("federation");

struct Fed {
    peer: Http,
    domain: String,
    peer_domain: String,
    b: User,
    b_admin: bool,
}

fn http_for(c: &Ctx, base: &str) -> Http {
    Http {
        base: base.trim_end_matches('/').to_string(),
        client: c.http.client.clone(),
    }
}

/// Registers on the peer (it needs open registration).
fn register_peer(c: &Ctx, peer: &Http) -> Result<(User, bool)> {
    let wk = peer.get("/.well-known/blastfurnace", None)?.ok()?;
    if wk["registration"] != "open" {
        return Err(skip("the peer needs open registration"));
    }
    let key = DeviceKey::generate();
    let handle = format!("cf-{}-peer", &new_id("x")[2..14]);
    let password = format!("cf-{}", &new_id("x")[2..]);
    let mut body = json!({"handle": handle, "name": "Conformance peer", "password": password,
            "device": {"public": key.public().to_b64(), "name": "blastfurnace-conformance"}});
    if wk["setup"]["needed"] == true {
        match &c.opts.peer_setup_token {
            Some(t) => body["setup_token"] = json!(t),
            None => return Err(skip("the peer needs setup: give --peer-setup-token")),
        }
    }
    let r = peer.post("/v1/register", None, &body)?.ok()?;
    Ok((
        User {
            handle,
            password,
            account: r["account"]["id"]
                .as_str()
                .context("account.id")?
                .to_string(),
            token: r["token"].as_str().context("token")?.to_string(),
            device: key.public().id(),
            key,
        },
        r["admin"] == true,
    ))
}

/// The server's federation record, turning federation on with `domain`
/// (and `hosts`) when it is off and `token` is an admin's.
fn ensure_on(h: &Http, token: Option<&str>, domain: &str, hosts: Value) -> Result<String> {
    let wk = h.get("/.well-known/blastfurnace", None)?.ok()?;
    if let Some(d) = wk["federation"]["domain"].as_str() {
        return Ok(d.to_string());
    }
    let Some(t) = token else {
        return Err(skip(
            "federation is off and the suite's account isn't an admin",
        ));
    };
    h.put(
        "/v1/admin/federation",
        Some(t),
        &json!({"enabled": true, "domain": domain, "url": h.base, "hosts": hosts}),
    )?
    .ok()?;
    Ok(domain.to_string())
}

fn signed_post(
    h: &Http,
    path: &str,
    from: &str,
    key: &DeviceKey,
    at: i64,
    body: &Value,
) -> Result<Resp> {
    let bytes = body.to_string().into_bytes();
    let hs = httpsig::sign(
        key,
        &federation::key_id(&key.public()),
        "POST",
        &format!("{}{path}", h.base),
        from,
        &bytes,
        at,
        &new_id("n")[2..],
    );
    h.send(
        "POST",
        path,
        None,
        Some(bytes),
        &[
            ("signature-input", &hs.signature_input),
            ("signature", &hs.signature),
            ("content-digest", &hs.content_digest),
            ("blastfurnace-from", &hs.from),
        ],
    )
}

fn wait_for(what: &str, mut f: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if f()? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(anyhow!("{what} didn't arrive within 30 seconds"))
}

pub(super) fn checks(c: &mut Ctx) {
    let Some(peer_url) = c.opts.peer.clone() else {
        return;
    };
    let mut fed: Option<Fed> = None;
    c.check(
        "federation.well-known",
        "14.2",
        "With federation on, the well-known document names the domain, endpoint and key",
        FEATURE,
        |c| {
            let a = c.a()?;
            let peer = http_for(c, &peer_url);
            let (b, b_admin) = register_peer(c, &peer)?;
            let hosts_a = json!({"conformance-b.test": peer.base});
            let hosts_b = json!({"conformance-a.test": c.http.base});
            let domain = ensure_on(
                &c.http,
                c.a_admin.then_some(a.token.as_str()),
                "conformance-a.test",
                hosts_a,
            )?;
            let peer_domain = ensure_on(
                &peer,
                b_admin.then_some(b.token.as_str()),
                "conformance-b.test",
                hosts_b,
            )?;
            let wk = c.http.get("/.well-known/blastfurnace", None)?.ok()?;
            let f = &wk["federation"];
            ensure!(
                f["domain"] == domain.as_str(),
                "federation.domain is {domain}"
            );
            ensure!(
                federation::valid_domain(f["domain"].as_str().unwrap_or("")),
                "federation.domain is a lower-case domain"
            );
            ensure!(
                f["endpoint"]
                    .as_str()
                    .is_some_and(|e| e.ends_with("/v1/federation")),
                "federation.endpoint ends /v1/federation"
            );
            let k = blastfurnace_proto::PublicDeviceKey::from_b64(f["key"].as_str().unwrap_or(""))
                .context("federation.key is a hybrid public key")?;
            ensure!(
                f["key_id"] == federation::key_id(&k).as_str(),
                "federation.key_id is the id of federation.key"
            );
            fed = Some(Fed {
                peer,
                domain,
                peer_domain,
                b,
                b_admin,
            });
            pass()
        },
    );
    let probe = json!({"link": "fl_000000000000000000000000", "events": []});
    c.check(
        "federation.unsigned",
        "14.3",
        "A server-to-server request without a signature is refused (401)",
        FEATURE,
        |c| {
            c.http
                .post("/v1/federation/events", None, &probe)?
                .error(&[401])?;
            pass()
        },
    );
    c.check(
        "federation.expired",
        "14.3",
        "A signature older than its expiry is refused (401)",
        FEATURE,
        |c| {
            let f = fed
                .as_ref()
                .ok_or_else(|| skip("needs federation.well-known"))?;
            let k = DeviceKey::generate();
            signed_post(
                &c.http,
                "/v1/federation/events",
                &f.peer_domain,
                &k,
                now_ms() / 1000 - 3600,
                &probe,
            )?
            .error(&[401])?;
            pass()
        },
    );
    c.check(
        "federation.forged",
        "14.3",
        "A request signed with another key than the sender's published one is refused",
        FEATURE,
        |c| {
            let f = fed
                .as_ref()
                .ok_or_else(|| skip("needs federation.well-known"))?;
            let k = DeviceKey::generate();
            signed_post(
                &c.http,
                "/v1/federation/events",
                &f.peer_domain,
                &k,
                now_ms() / 1000,
                &probe,
            )?
            .error(&[401, 403])?;
            pass()
        },
    );
    c.check(
        "federation.unlinked",
        "14.3",
        "A signed request from a server without a link is refused (403)",
        FEATURE,
        |c| {
            let k = DeviceKey::generate();
            signed_post(
                &c.http,
                "/v1/federation/events",
                "unlinked.invalid",
                &k,
                now_ms() / 1000,
                &probe,
            )?
            .error(&[403])?;
            pass()
        },
    );
    let mut shared: Option<String> = None;
    c.check(
        "federation.invite-accept",
        "14.5",
        "A space admin invites the peer's domain; the peer's admin sees the same code and accepts",
        FEATURE,
        |c| {
            let f = fed
                .as_ref()
                .ok_or_else(|| skip("needs federation.well-known"))?;
            if !f.b_admin {
                return Err(skip("the suite's account on the peer isn't its admin"));
            }
            let a = c.a()?;
            let st = c.http.get("/v1/federation/status", Some(&a.token))?.ok()?;
            let agent = st["agent"]
                .as_str()
                .context("status names the federation agent")?
                .to_string();
            let space = new_id("s");
            c.accept(
                &a,
                &a.ev(&space, space_op(SpaceKind::Closed)),
                "the shared space",
            )?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&agent, Role::Admin)),
                "making the agent an admin",
            )?;
            c.accept(
                &a,
                &a.ev(&space, post_op(&new_id("p"), "Before the link", None)),
                "a post",
            )?;
            let inv = c
                .http
                .post(
                    &format!("/v1/spaces/{space}/federation/invites"),
                    Some(&a.token),
                    &json!({"domain": f.peer_domain}),
                )?
                .ok()?;
            let link = inv["link"]
                .as_str()
                .context("the answer names the link")?
                .to_string();
            let reqs = f
                .peer
                .get("/v1/admin/federation/requests", Some(&f.b.token))?
                .ok()?;
            let r = reqs["requests"]
                .as_array()
                .and_then(|v| v.iter().find(|r| r["id"] == link.as_str()))
                .context("the peer lists the request")?;
            ensure!(
                r["code"] == inv["code"],
                "both sides show the same verification code"
            );
            ensure!(
                r["peer"] == f.domain.as_str(),
                "the request names the host's domain"
            );
            f.peer
                .post(
                    &format!("/v1/admin/federation/requests/{link}/accept"),
                    Some(&f.b.token),
                    &json!({}),
                )?
                .ok()?;
            // Single use.
            f.peer
                .post(
                    &format!("/v1/admin/federation/requests/{link}/accept"),
                    Some(&f.b.token),
                    &json!({}),
                )?
                .error(&[400, 403, 404])?;
            shared = Some(space);
            pass()
        },
    );
    c.check(
        "federation.replicate",
        "14.6",
        "Posts from each side reach the other through the host",
        FEATURE,
        |c| {
            let f = fed
                .as_ref()
                .ok_or_else(|| skip("needs federation.well-known"))?;
            let space = shared
                .clone()
                .ok_or_else(|| skip("needs federation.invite-accept"))?;
            let a = c.a()?;
            let sees = |h: &Http, u: &User, title: &str| -> Result<bool> {
                let r = h.get(
                    &format!("/v1/spaces/{space}/events?since=0&limit=5000"),
                    Some(&u.token),
                )?;
                if r.status != 200 {
                    return Ok(false);
                }
                Ok(r.body["entries"].as_array().is_some_and(|es| {
                    es.iter()
                        .any(|e| e["event"]["event"]["op"]["title"] == title)
                }))
            };
            wait_for("the backfill at the peer", || {
                sees(&f.peer, &f.b, "Before the link")
            })?;
            c.accept(
                &a,
                &a.ev(&space, post_op(&new_id("p"), "From the host", None)),
                "a host post",
            )?;
            wait_for("the host's post at the peer", || {
                let _ = f
                    .peer
                    .post("/v1/admin/federation/sync", Some(&f.b.token), &json!({}));
                sees(&f.peer, &f.b, "From the host")
            })?;
            let ev = f.b.ev(&space, post_op(&new_id("p"), "From the peer", None));
            let r = f
                .peer
                .post("/v1/events", Some(&f.b.token), &json!({"events": [ev]}))?
                .ok()?;
            accepted(&r["results"][0]).context("the peer forwards its member's post")?;
            wait_for("the peer's post at the host", || {
                sees(&c.http, &a, "From the peer")
            })?;
            pass()
        },
    );
    platform(c, fed.as_ref(), shared.as_deref());
}

/// Uploads a whole file in one request (`files.attachments` 2).
fn upload_one(
    h: &Http,
    u: &User,
    content: &[u8],
    name: &str,
) -> Result<blastfurnace_proto::FileRef> {
    use sha2::{Digest, Sha256};
    let v = h
        .send(
            "POST",
            &format!(
                "/v1/files/uploads?name={name}&mime=text/plain&sha256={}",
                hex::encode(Sha256::digest(content))
            ),
            Some(&u.token),
            Some(content.to_vec()),
            &[("content-type", "application/octet-stream")],
        )?
        .ok()?;
    let f: blastfurnace_proto::FileRef =
        serde_json::from_value(v["file"].clone()).context("the upload answers {file}")?;
    Ok(f)
}

/// Whether `u` at `h` sees a post titled `title` in `space`.
fn sees(h: &Http, u: &User, space: &str, title: &str) -> Result<bool> {
    let r = h.get(
        &format!("/v1/spaces/{space}/events?since=0&limit=5000"),
        Some(&u.token),
    )?;
    if r.status != 200 {
        return Ok(false);
    }
    Ok(r.body["entries"].as_array().is_some_and(|es| {
        es.iter()
            .any(|e| e["event"]["event"]["op"]["title"] == title)
    }))
}

/// Federation version 2: files in shared spaces (§14.9) and fork links
/// between a community and its fork on another server (§14.11).
fn platform(c: &mut Ctx, fed: Option<&Fed>, shared: Option<&str>) {
    let v2 = |c: &Ctx| -> Result<()> {
        if !c.caps.as_ref().is_some_and(|k| k.has("federation", 2)) {
            return Err(skip("needs federation version 2"));
        }
        Ok(())
    };
    c.check(
        "federation.files",
        "14.9",
        "A file attached at either server is read at the other with the same bytes",
        FEATURE,
        |c| {
            v2(c)?;
            if !c
                .caps
                .as_ref()
                .is_some_and(|k| k.has("files.attachments", 2))
            {
                return Err(skip("needs files.attachments version 2"));
            }
            let f = fed.ok_or_else(|| skip("needs federation.well-known"))?;
            let space = shared
                .map(str::to_string)
                .ok_or_else(|| skip("needs federation.invite-accept"))?;
            let a = c.a()?;
            let sync = |c: &Ctx| {
                let _ = f
                    .peer
                    .post("/v1/admin/federation/sync", Some(&f.b.token), &json!({}));
                if c.a_admin {
                    let _ = c
                        .http
                        .post("/v1/admin/federation/sync", Some(&a.token), &json!({}));
                }
            };
            // The partner's person attaches; the host holds the file.
            let theirs = b"A file from the partner's side.\n".repeat(20);
            let bp = new_id("p");
            let ev = f.b.ev(&space, post_op(&bp, "Partner file", None));
            let r = f
                .peer
                .post("/v1/events", Some(&f.b.token), &json!({"events": [ev]}))?
                .ok()?;
            accepted(&r["results"][0]).context("the partner forwards its member's post")?;
            let fb = upload_one(&f.peer, &f.b, &theirs, "partner.txt")?;
            let ev = f.b.ev(
                &space,
                Op::Attach {
                    target: bp,
                    file: fb.clone(),
                    on: true,
                },
            );
            let r = f
                .peer
                .post("/v1/events", Some(&f.b.token), &json!({"events": [ev]}))?
                .ok()?;
            accepted(&r["results"][0])
                .context("the partner forwards the attach once the host has the file")?;
            wait_for("the partner's file at the host", || {
                sync(c);
                let r = c
                    .http
                    .get(&format!("/v1/files/{}", fb.id), Some(&a.token))?;
                Ok(r.status == 200 && r.text.as_bytes() == theirs.as_slice())
            })?;
            // The host's person attaches; the partner fetches it on first read.
            let mine = b"A file from the host's side.\n".repeat(20);
            let ap = new_id("p");
            c.accept(
                &a,
                &a.ev(&space, post_op(&ap, "Host file", None)),
                "a host post",
            )?;
            let fa = upload_one(&c.http, &a, &mine, "host.txt")?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::Attach {
                        target: ap,
                        file: fa.clone(),
                        on: true,
                    },
                ),
                "attaching at the host",
            )?;
            wait_for("the host's file at the partner", || {
                sync(c);
                let r = f
                    .peer
                    .get(&format!("/v1/files/{}", fa.id), Some(&f.b.token))?;
                Ok(r.status == 200 && r.text.as_bytes() == mine.as_slice())
            })?;
            // Files aren't served to a server that isn't linked.
            let k = DeviceKey::generate();
            let path = format!(
                "/v1/federation/files/{}?link=fl_000000000000000000000000&account={}",
                fa.id, f.b.account
            );
            let hs = httpsig::sign(
                &k,
                &federation::key_id(&k.public()),
                "GET",
                &format!("{}{path}", c.http.base),
                "unlinked.invalid",
                b"",
                now_ms() / 1000,
                &new_id("n")[2..],
            );
            c.http
                .send(
                    "GET",
                    &path,
                    None,
                    None,
                    &[
                        ("signature-input", &hs.signature_input),
                        ("signature", &hs.signature),
                        ("content-digest", &hs.content_digest),
                        ("blastfurnace-from", &hs.from),
                    ],
                )?
                .error(&[401, 403, 404])?;
            pass()
        },
    );
    c.check(
        "federation.fork-link",
        "14.11",
        "A fork on another server links with its original once the original's owner accepts; new posts are mirrored",
        FEATURE,
        |c| {
            v2(c)?;
            if !c.caps.as_ref().is_some_and(|k| k.has("community.directory", 2) && k.has("community", 1)) {
                return Err(skip("needs community and community.directory version 2"));
            }
            let f = fed.ok_or_else(|| skip("needs federation.well-known"))?;
            let a = c.a()?;
            let bot = c.wk["bot"]
                .as_str()
                .ok_or_else(|| skip("the server names no bot account"))?
                .to_string();
            let space = new_id("s");
            c.accept(&a, &a.ev(&space, space_op(SpaceKind::Closed)), "a community's space")?;
            c.accept(&a, &a.ev(&space, member_op(&bot, Role::Admin)), "adding the server's bot")?;
            let com = c
                .http
                .post(&format!("/v1/community/{space}/enable"), Some(&a.token), &json!({}))?
                .ok()?;
            if com["state"] != "active" {
                return Err(skip("new communities wait for a server admin's approval here"));
            }
            c.accept(&a, &a.ev(&space, post_op(&new_id("p"), "Before the fork", None)), "a post")?;
            let bundle = c
                .http
                .post(&format!("/v1/community/{space}/export"), Some(&a.token), &json!({}))?
                .ok()?;
            let imp = f.peer.post("/v1/community/import", Some(&f.b.token), &bundle)?.ok()?;
            let fork = imp["space"].as_str().context("the import names the fork")?.to_string();
            ensure!(
                imp["forked_from"]["space"] == space.as_str(),
                "the fork is marked forked_from the original: {imp}"
            );
            let link = f
                .peer
                .post(
                    &format!("/v1/community/{fork}/forks"),
                    Some(&f.b.token),
                    &json!({"domain": f.domain}),
                )?
                .ok()?;
            let id = link["id"].as_str().context("the request answers the link")?.to_string();
            ensure!(link["state"] == "requested", "the fork's side is requested: {link}");
            let here = c
                .http
                .get(&format!("/v1/community/{space}/forks"), Some(&a.token))?
                .ok()?;
            ensure!(
                here["links"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|x| x["id"] == id.as_str() && x["state"] == "pending")),
                "the original's side waits for its owner: {here}"
            );
            // Only the original's owner answers.
            f.peer
                .post(&format!("/v1/community/forks/{id}"), Some(&f.b.token), &json!({"do": "accept"}))?
                .error(&[400, 403])?;
            c.http
                .post(&format!("/v1/community/forks/{id}"), Some(&a.token), &json!({"do": "accept"}))?
                .ok()?;
            c.accept(&a, &a.ev(&space, post_op(&new_id("p"), "After the link", None)), "a post")?;
            wait_for("the original's post at the fork", || {
                if c.a_admin {
                    let _ = c.http.post("/v1/admin/federation/sync", Some(&a.token), &json!({}));
                }
                sees(&f.peer, &f.b, &fork, "After the link")
            })?;
            c.http
                .post(&format!("/v1/community/forks/{id}"), Some(&a.token), &json!({"do": "stop"}))?
                .ok()?;
            pass()
        },
    );
}
