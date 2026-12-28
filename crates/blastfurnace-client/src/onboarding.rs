// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Getting in and bringing others (features `signin.email`, `invites` 2,
//! `pairing`, `signup.git`): the client actions. docs/protocol/onboarding.md
//! has the flows.
//!
//! Pairing's checks are here, on both devices: each works out the number
//! from the keys and nonces it holds itself, the new one checks the old
//! one's commitment and signed approval, and the old one signs only for
//! the number a person typed or confirmed. The server is never believed.

use crate::{Client, Session};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::pairing::{self as pair, Approval};
use blastfurnace_proto::{now_ms, Op, PublicDeviceKey, Role};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const T: Duration = Duration::from_secs(30);
/// Library keys.
const FLOWS: &str = "signin_flows";
const PAIRING: &str = "pairing";

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.is_empty())
        .with_context(|| format!("{k} is required"))
}

fn enc(v: &str) -> String {
    crate::actions::urlencoding(v)
}

/// The request without `action` and these keys.
fn body(r: &Value, drop: &[&str]) -> Value {
    let mut b = r.clone();
    if let Some(o) = b.as_object_mut() {
        o.remove("action");
        o.retain(|k, v| !v.is_null() && !drop.contains(&k.as_str()));
    }
    b
}

/// POSTs to a server without a session.
fn open_post(c: &Client, server: &str, path: &str, body: &Value) -> Result<Value> {
    let server = crate::normalize_server(server)?;
    c.send(
        c.http
            .post(c.url(&server, path))
            .json(body)
            .timeout(crate::net::patient(T)),
    )
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "email_start" => return email_start(c, r),
        "email_verify" => return email_verify(c, r),
        "git_verify" => {
            return open_post(
                c,
                s(r, "server")?,
                "/v1/signin/git",
                &json!({"host": s(r, "host")?, "token": s(r, "token")?}),
            )
        }
        "sso_providers" => {
            let server = crate::normalize_server(s(r, "server")?)?;
            return c.send(
                c.http
                    .get(c.url(&server, "/v1/signin/sso/providers"))
                    .timeout(T),
            );
        }
        "sso_start" => return sso_start(c, r),
        "sso_finish" => return sso_finish(c, r),
        "invite_accept" => return accept(c, r),
        "pair_claim" => return pair_claim(c, r),
        "pair_status" => return pair_status(c, r),
        _ => {}
    }
    let sess = c.require_session()?;
    match action {
        "identity" => c.get(&sess, "/v1/account/identity", T),
        "identity_link" => c.post(
            &sess,
            "/v1/account/identity",
            &json!({"ticket": s(r, "ticket")?}),
        ),
        "identity_unlink" => match r["host"].as_str() {
            Some(h) => c.delete(&sess, &format!("/v1/account/identity?host={}", enc(h))),
            None => c.delete(&sess, "/v1/account/identity"),
        },
        "signup_settings" => {
            let b = body(r, &[]);
            if b.as_object().is_some_and(|o| o.is_empty()) {
                c.get(&sess, "/v1/admin/signup", T)
            } else {
                c.put(&sess, "/v1/admin/signup", &b)
            }
        }
        "account_emails" => c.get(&sess, "/v1/admin/emails", T),
        "sso_settings" => match r.get("providers") {
            Some(p) => c.put(&sess, "/v1/admin/sso", &json!({"providers": p})),
            None => c.get(&sess, "/v1/admin/sso", T),
        },
        "scim_token_create" => c.post(
            &sess,
            "/v1/admin/scim/tokens",
            &json!({"name": r["name"].as_str().unwrap_or("SCIM")}),
        ),
        "scim_tokens" => c.get(&sess, "/v1/admin/scim/tokens", T),
        "scim_token_remove" => c.delete(
            &sess,
            &format!("/v1/admin/scim/tokens/{}", enc(s(r, "id")?)),
        ),
        "git_people" => c.post(&sess, "/v1/git/people", &body(r, &[])),
        "invites_send" => {
            add_furnace(c, r)?;
            c.post(&sess, "/v1/invites", &body(r, &["add_furnace"]))
        }
        "invite_link" => {
            add_furnace(c, r)?;
            c.post(&sess, "/v1/invites/link", &body(r, &["add_furnace"]))
        }
        "invites" => {
            let all = r["all"].as_bool().unwrap_or(false);
            c.get(&sess, &format!("/v1/invites?all={all}"), T)
        }
        "invite_revoke" => c.delete(&sess, &format!("/v1/invites/{}", enc(s(r, "invite")?))),
        "pair_start" => pair_start(c, &sess, r["via"].as_str()),
        "pair_approve" => pair_approve(c, &sess, r),
        "pair_reject" => {
            let st = state(c, "old")?;
            let v = c.post(
                &sess,
                &format!("/v1/pair/{}/decide", enc(s(&st, "pair")?)),
                &json!({"approve": false}),
            )?;
            forget(c)?;
            Ok(v)
        }
        a => bail!("unknown action {a}"),
    }
}

// MARK: single sign-on

const SSO_FLOW: &str = "sso_flow";

/// Starts a sign-in at an identity provider: answers the address to open
/// in a browser. The secret that collects the result stays here.
fn sso_start(c: &Client, r: &Value) -> Result<Value> {
    let server = crate::normalize_server(s(r, "server")?)?;
    let flow = {
        use rand::RngCore;
        let mut b = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut b);
        hex::encode(b)
    };
    let v = open_post(
        c,
        &server,
        "/v1/signin/sso/start",
        &json!({"provider": s(r, "provider")?, "flow": flow}),
    )?;
    c.with_store(|st| {
        st.meta_set(
            SSO_FLOW,
            &json!({"server": server, "flow": flow}).to_string(),
        )
    })?;
    Ok(v)
}

/// After the browser came back: `{pending: true}` until it has, then the
/// ticket's answer, to `sign_in` or `register` with.
fn sso_finish(c: &Client, r: &Value) -> Result<Value> {
    let server = crate::normalize_server(s(r, "server")?)?;
    let kept: Value = c
        .with_store(|st| st.meta_get(SSO_FLOW))?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(Value::Null);
    ensure!(
        kept["server"] == server.as_str(),
        "start the sign-in first (sso_start), from this device"
    );
    let v = open_post(
        c,
        &server,
        "/v1/signin/sso/finish",
        &json!({"flow": kept["flow"]}),
    )?;
    if v["pending"] != true {
        c.with_store(|st| st.meta_set(SSO_FLOW, "null"))?;
    }
    Ok(v)
}

// MARK: email

/// Asks for a code. The secret that ties the code to this library is kept
/// here; the last three, so an older mail's code still works.
fn email_start(c: &Client, r: &Value) -> Result<Value> {
    let server = crate::normalize_server(s(r, "server")?)?;
    let email = s(r, "email")?.trim().to_lowercase();
    let mut v = open_post(c, &server, "/v1/signin/email", &json!({"email": email}))?;
    let flow = v["flow"].as_str().context("no flow")?.to_string();
    let key = format!("{server}|{email}");
    let mut kept = flows(c, &key)?;
    kept.insert(0, flow);
    kept.truncate(3);
    c.with_store(|st| st.meta_set(FLOWS, &json!({"for": key, "flows": kept}).to_string()))?;
    if let Some(o) = v.as_object_mut() {
        o.remove("flow");
    }
    Ok(v)
}

fn flows(c: &Client, key: &str) -> Result<Vec<String>> {
    let v: Value = c
        .with_store(|st| st.meta_get(FLOWS))?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(Value::Null);
    Ok(if v["for"] == key {
        serde_json::from_value(v["flows"].clone()).unwrap_or_default()
    } else {
        vec![]
    })
}

fn email_verify(c: &Client, r: &Value) -> Result<Value> {
    let server = crate::normalize_server(s(r, "server")?)?;
    let email = s(r, "email")?.trim().to_lowercase();
    let code = s(r, "code")?;
    let flows = flows(c, &format!("{server}|{email}"))?;
    ensure!(
        !flows.is_empty(),
        "ask for a code first (email_start), from this device"
    );
    let mut last = None;
    for flow in flows {
        match open_post(
            c,
            &server,
            "/v1/signin/email/verify",
            &json!({"email": email, "code": code, "flow": flow}),
        ) {
            Ok(v) => {
                c.with_store(|st| st.meta_set(FLOWS, "null"))?;
                return Ok(v);
            }
            Err(e) => last = last.or(Some(e)),
        }
    }
    Err(last.context("that code is wrong or has expired")?)
}

// MARK: invites

/// Makes @furnace an admin of the invite's spaces, which lets it sign
/// people in when they accept: only when asked to.
fn add_furnace(c: &Client, r: &Value) -> Result<()> {
    if r["add_furnace"] != true {
        return Ok(());
    }
    let bot = furnace(c)?;
    for sp in r["spaces"].as_array().into_iter().flatten() {
        if let Some(sp) = sp.as_str() {
            crate::communities::ensure_member(c, sp, &bot, Role::Admin)?;
        }
    }
    Ok(())
}

/// The server's @furnace. Synced for only when this device doesn't know it
/// yet: a sync waits for one already running, and an app's waiting sync
/// can hold that for half a minute.
pub(crate) fn furnace(c: &Client) -> Result<String> {
    let known = || c.with_store(|st| st.account_by_handle("furnace"));
    let found = match known()? {
        Some(a) => a,
        None => {
            let _ = c.sync_quiet(0);
            known()?.context("this server has no @furnace")?
        }
    };
    Ok(found.id)
}

/// The server and code of an invite, from either form of its link.
fn invite_of(r: &Value) -> Result<(Option<String>, String)> {
    let Some(url) = r["url"].as_str().map(str::trim) else {
        return Ok((
            r["server"].as_str().map(str::to_string),
            s(r, "code")?.to_string(),
        ));
    };
    if let Some(q) = url.strip_prefix("blastfurnace://join?") {
        let q = query(q);
        let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let code = get("invite")
            .or_else(|| get("code"))
            .context("invalid: that link has no invite in it")?;
        return Ok((get("server"), code));
    }
    let (base, code) = url
        .trim_end_matches('/')
        .rsplit_once("/join/")
        .context("invalid: that isn't an invite link (…/join/<code>)")?;
    Ok((Some(base.to_string()), code.to_string()))
}

fn query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.to_string(), unenc(v)))
        .collect()
}

fn unenc(v: &str) -> String {
    let b = v.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = v.get(i + 1..i + 3).filter(|_| b[i] == b'%');
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(x) => {
                out.push(x);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `invite_accept`: makes the account when signed out, then joins the
/// invite's spaces. A community's join link works too.
fn accept(c: &Client, r: &Value) -> Result<Value> {
    if let (Some(id), Some(sess)) = (r["invite"].as_str(), c.session()?) {
        let v = c.post(&sess, "/v1/invites/accept", &json!({"invite": id}))?;
        return joined(c, &sess, &v);
    }
    let (server, code) = invite_of(r)?;
    let sess = c.session()?;
    let at = match (&server, &sess) {
        (Some(sv), _) => crate::normalize_server(sv)?,
        (None, Some(sess)) => sess.server.clone(),
        (None, None) => bail!("server is required (or give the invite link as url)"),
    };
    ensure!(
        sess.as_ref().is_none_or(|x| c.same_server(x, &at)),
        "that invite is for another server: {at}"
    );
    let info = c.send(
        c.http
            .get(c.url(&at, &format!("/v1/public/join/{}", enc(&code))))
            .timeout(crate::net::patient(T)),
    )?;
    // The link for a new team's first admin makes that admin's account.
    ensure!(
        info["kind"] != "setup" || sess.is_none(),
        "that link makes a new team's first admin: open it signed out"
    );
    if info["kind"] != "invite" && info["kind"] != "setup" {
        let mut b = body(r, &["url", "server", "code"]);
        b["action"] = json!("community_join");
        b["server"] = json!(at);
        b["code"] = json!(code);
        return crate::communities::action(c, "community_join", &b);
    }
    match sess {
        Some(sess) => {
            let v = c.post(&sess, "/v1/invites/accept", &json!({"code": code}))?;
            joined(c, &sess, &v)
        }
        None => {
            let (sess, r) = c.sign_in_full(
                &at,
                json!({"handle": s(r, "handle")?, "name": r["name"].as_str().unwrap_or(""),
                       "password": s(r, "password")?, "invite": code, "ticket": r["ticket"].as_str(),
                       "agent": r["agent"].as_bool().unwrap_or(false)}),
                true,
            )?;
            joined(c, &sess, &r["spaces"])
        }
    }
}

/// Joins the open spaces the server left to this device, and syncs.
pub(crate) fn joined(c: &Client, sess: &Session, v: &Value) -> Result<Value> {
    let _ = c.sync_quiet(0);
    let list = |k: &str| -> Vec<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    let mut spaces = list("joined");
    for sp in list("join") {
        let op = Op::MemberSet {
            account: sess.account.clone(),
            role: Role::Member,
        };
        if c.submit_now(&sp, op).is_ok() {
            spaces.push(sp);
        }
    }
    Ok(
        json!({"account": sess.account, "handle": sess.handle, "name": sess.name, "server": sess.server, "spaces": spaces}),
    )
}

// MARK: pairing

/// This library's pairing, on the side (`old`, `new`) an action needs.
fn state(c: &Client, side: &str) -> Result<Value> {
    c.with_store(|st| st.meta_get(PAIRING))?
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .filter(|v| side.is_empty() || v["side"] == side)
        .context("not found: no pairing is going on here")
}

fn keep(c: &Client, v: &Value) -> Result<()> {
    c.with_store(|st| st.meta_set(PAIRING, &v.to_string()))
}

fn forget(c: &Client) -> Result<()> {
    c.with_store(|st| st.meta_set(PAIRING, "null"))
}

fn pair_start(c: &Client, sess: &Session, via: Option<&str>) -> Result<Value> {
    let server = crate::reach::address(c, sess, via)?;
    let me = c.device_key()?.public();
    let nonce = pair::nonce();
    let v = c.post(
        sess,
        "/v1/pair",
        &json!({"commitment": pair::commitment(&me, &nonce)?}),
    )?;
    keep(
        c,
        &json!({"side": "old", "pair": v["pair"], "nonce": nonce}),
    )?;
    let code = s(&v, "code")?;
    // The key's id in the QR code lets the new device refuse another key
    // before anyone compares numbers.
    let url = format!(
        "blastfurnace://pair?server={}&code={}&k={}",
        enc(&server),
        enc(&pair::clean_code(code)),
        enc(&me.id())
    );
    Ok(
        json!({"pair": v["pair"], "code": code, "url": url, "server": server,
        "needs": crate::reach::on_tailnet(&server).then_some("tailscale"),
        "expires_at": v["expires_at"], "state": "waiting"}),
    )
}

fn pair_claim(c: &Client, r: &Value) -> Result<Value> {
    ensure!(
        c.session()?.is_none(),
        "this library is signed in already; sign out first, or pair from it with pair_start"
    );
    let (server, code, want) = match r["url"].as_str().map(str::trim) {
        Some(u) => {
            let q = query(
                u.strip_prefix("blastfurnace://pair?")
                    .context("invalid: that isn't a pairing code")?,
            );
            let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            (
                get("server").context("invalid: that pairing code names no server")?,
                get("code").context("invalid: that isn't a pairing code")?,
                get("k"),
            )
        }
        None => (s(r, "server")?.to_string(), s(r, "code")?.to_string(), None),
    };
    let server = crate::normalize_server(&server)?;
    c.check_server(&server)?;
    let me = c.device_key()?.public();
    let v = open_post(
        c,
        &server,
        "/v1/signin/pair",
        &json!({"code": code, "device": {"public": me.to_b64(), "name": crate::net::device_name()}}),
    )?;
    let old = PublicDeviceKey::from_b64(s(&v, "old_public")?)?;
    ensure!(
        want.is_none_or(|k| k == old.id()),
        "forbidden: the server named another device than the code did; don't go on, and tell your admin"
    );
    // Kept before the nonce goes out: the commitment is fixed by now.
    let nonce = pair::nonce();
    keep(
        c,
        &json!({"side": "new", "server": server, "pair": v["pair"], "claim": v["claim"],
            "commitment": s(&v, "commitment")?, "old_public": old.to_b64(), "nonce": nonce,
            "account": v["account"]}),
    )?;
    open_post(
        c,
        &server,
        "/v1/signin/pair/nonce",
        &json!({"pair": v["pair"], "claim": v["claim"], "nonce": nonce}),
    )?;
    Ok(
        json!({"pair": v["pair"], "state": "answered", "server": server,
        "account": v["account"], "expires_at": v["expires_at"]}),
    )
}

/// `pair_status {wait?}`, on either device. Moves the exchange on, and
/// answers the number once both nonces are known.
fn pair_status(c: &Client, r: &Value) -> Result<Value> {
    let wait = Duration::from_secs(r["wait"].as_u64().unwrap_or(0).min(60));
    let end = Instant::now() + wait;
    let seen = state(c, "")?["seen"].clone();
    loop {
        let mut st = state(c, "")?;
        let v = if st["side"] == "old" {
            old_status(c, &mut st)?
        } else {
            new_status(c, &mut st)?
        };
        if v["state"] != seen || Instant::now() >= end {
            if matches!(v["state"].as_str(), Some("done" | "rejected" | "expired")) {
                forget(c)?;
            } else {
                st["seen"] = v["state"].clone();
                keep(c, &st)?;
            }
            return Ok(v);
        }
        std::thread::sleep(Duration::from_secs(1).min(wait));
    }
}

fn old_status(c: &Client, st: &mut Value) -> Result<Value> {
    let sess = c.require_session()?;
    let id = s(st, "pair")?.to_string();
    let path = format!("/v1/pair/{}", enc(&id));
    let mut v = c.get(&sess, &path, T)?;
    // The first key and nonce the server gave stay: a later answer can't
    // swap them after the number was shown.
    if st["new_public"].is_null() && v["new_nonce"].is_string() {
        st["new_public"] = v["new_public"].clone();
        st["new_name"] = v["new_name"].clone();
        st["new_nonce"] = v["new_nonce"].clone();
        keep(c, st)?;
    }
    if v["state"] == "answered" {
        v = c.post(
            &sess,
            &format!("{path}/reveal"),
            &json!({"nonce": st["nonce"]}),
        )?;
    }
    let mut out =
        json!({"side": "old", "pair": id, "state": v["state"], "expires_at": v["expires_at"]});
    if st["new_public"].is_string() {
        let new = PublicDeviceKey::from_b64(s(st, "new_public")?)?;
        out["device"] = json!({"id": new.id(), "name": st["new_name"]});
        if matches!(v["state"].as_str(), Some("ready" | "approved" | "done")) {
            let n = pair::number(
                &id,
                &c.device_key()?.public(),
                &new,
                s(st, "nonce")?,
                s(st, "new_nonce")?,
            )?;
            st["number"] = json!(n);
            out["number"] = json!(n);
        }
    }
    Ok(out)
}

fn new_status(c: &Client, st: &mut Value) -> Result<Value> {
    let server = s(st, "server")?.to_string();
    let id = s(st, "pair")?.to_string();
    let v = open_post(
        c,
        &server,
        "/v1/signin/pair/status",
        &json!({"pair": id, "claim": st["claim"]}),
    )?;
    let mut out = json!({"side": "new", "pair": id, "state": v["state"], "server": server,
        "account": st["account"], "expires_at": v["expires_at"]});
    let me = c.device_key()?.public();
    let old = PublicDeviceKey::from_b64(s(st, "old_public")?)?;
    if st["old_nonce"].is_null() {
        if let Some(n) = v["old_nonce"].as_str() {
            if pair::commitment(&old, n)? != s(st, "commitment")? {
                forget(c)?;
                bail!("forbidden: the pairing was tampered with on the way; don't go on, and tell your admin");
            }
            st["old_nonce"] = json!(n);
            st["number"] = json!(pair::number(&id, &old, &me, n, s(st, "nonce")?)?);
        }
    }
    out["number"] = st["number"].clone();
    if v["state"] == "done" {
        // The session counts only with the old device's own signature over
        // this device's key and the number shown here.
        let ap: Approval = serde_json::from_value(v["approval"].clone())
            .context("forbidden: the old device's approval is missing")?;
        let good = ap.verify(&old, v["sig"].as_str().unwrap_or(""));
        if good.is_err()
            || ap.pair != id
            || ap.device != me.to_b64()
            || st["number"] != ap.number.as_str()
            || v["session"]["account"]["id"] != ap.account.as_str()
        {
            forget(c)?;
            bail!(
                "forbidden: the old device didn't approve this; don't go on, and tell your admin"
            );
        }
        let sess = c.keep_session(&server, &v["session"])?;
        let _ = c.sync_quiet(0);
        out["account"] = json!({"id": sess.account, "handle": sess.handle, "name": sess.name});
    }
    Ok(out)
}

fn pair_approve(c: &Client, sess: &Session, r: &Value) -> Result<Value> {
    let st = state(c, "old")?;
    let number = s(&st, "number")
        .context("invalid: the new device isn't ready; look at pair_status first")?;
    // The person says which number they saw, so an app can't approve
    // without having shown one.
    ensure!(
        pair::digits(s(r, "number")?) == pair::digits(number),
        "forbidden: that isn't the number this device shows; if the two devices show different numbers, reject the pairing"
    );
    let key = c.device_key()?;
    let ap = Approval {
        v: 1,
        pair: s(&st, "pair")?.to_string(),
        account: sess.account.clone(),
        by: key.public().id(),
        device: s(&st, "new_public")?.to_string(),
        number: number.to_string(),
        ts: now_ms(),
    };
    let sig = ap.sign(&key)?;
    let v = c.post(
        sess,
        &format!("/v1/pair/{}/decide", enc(&ap.pair)),
        &json!({"approve": true, "approval": ap, "sig": sig}),
    )?;
    forget(c)?;
    // In the device log too, when this device is trusted (devices.log).
    let approved = crate::devicetrust::add_paired(c, sess, &ap.device);
    let mut v = v;
    if let Some(o) = v.as_object_mut() {
        o.insert("approved".into(), json!(approved));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_links_of_both_forms() {
        let (sv, code) = invite_of(&json!({"url": "https://bf.example.com/join/abc_-1/"})).unwrap();
        assert_eq!(
            (sv.as_deref(), code.as_str()),
            (Some("https://bf.example.com"), "abc_-1")
        );
        let (sv, code) = invite_of(
            &json!({"url": "blastfurnace://join?server=https%3A%2F%2Fbf.example.com&invite=abc"}),
        )
        .unwrap();
        assert_eq!(
            (sv.as_deref(), code.as_str()),
            (Some("https://bf.example.com"), "abc")
        );
        assert!(invite_of(&json!({"url": "https://bf.example.com/"})).is_err());
        assert_eq!(unenc("a%20b%"), "a b%");
        assert_eq!(unenc("%é"), "%é");
    }
}
