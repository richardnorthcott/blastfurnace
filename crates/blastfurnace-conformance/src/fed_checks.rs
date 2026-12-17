// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Federation checks (spec §14): run when the server advertises
//! `federation` and a second server is given with `--peer`. With admin
//! accounts on both (the first account on a fresh server is its admin),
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
    let r = peer
        .post(
            "/v1/register",
            None,
            &json!({"handle": handle, "name": "Conformance peer", "password": password,
                    "device": {"public": key.public().to_b64(), "name": "blastfurnace-conformance"}}),
        )?
        .ok()?;
    let _ = c;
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
}
