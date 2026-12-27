// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTP for federation: the signed server-to-server routes under
//! `/v1/federation/`, the server admin's under `/v1/admin/federation/`,
//! and a space's under `/v1/spaces/{id}/federation`.

use super::*;
use crate::{auth, blocking, ApiError, ApiResult};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/federation/status", get(status))
        .route("/v1/federation/invites", post(s2s_invite))
        .route("/v1/federation/accept", post(s2s_accept))
        .route("/v1/federation/decline", post(s2s_decline))
        .route("/v1/federation/events", post(s2s_events))
        .route("/v1/federation/spaces/{space}/events", get(s2s_pull))
        .route("/v1/federation/push", post(s2s_push))
        .route("/v1/federation/link", post(s2s_link))
        .route("/v1/federation/key", post(s2s_key))
        .route("/v1/admin/federation", get(admin_get).put(admin_put))
        .route("/v1/admin/federation/requests", get(admin_requests))
        .route(
            "/v1/admin/federation/requests/{id}/accept",
            post(admin_accept),
        )
        .route(
            "/v1/admin/federation/requests/{id}/decline",
            post(admin_decline),
        )
        .route("/v1/admin/federation/links", get(admin_links))
        .route("/v1/admin/federation/links/{id}", post(admin_link_action))
        .route("/v1/admin/federation/blocks", post(admin_block))
        .route("/v1/admin/federation/rotate", post(admin_rotate))
        .route("/v1/admin/federation/sync", post(admin_sync))
        .route("/v1/spaces/{id}/federation", get(space_get))
        .route("/v1/spaces/{id}/federation/invites", post(space_invite))
        .route(
            "/v1/spaces/{id}/federation/links/{link}",
            post(space_link_action),
        )
        .merge(super::files::routes())
        .merge(super::voice::routes())
        .merge(super::forks::routes())
}

/// Errors of a federation route: `unsigned:` is 401, `offline:` 502.
fn api(e: anyhow::Error) -> ApiError {
    let m = e.to_string();
    if m.starts_with("unsigned") {
        return ApiError(StatusCode::UNAUTHORIZED, m);
    }
    if m.starts_with("offline") {
        return ApiError(StatusCode::BAD_GATEWAY, m);
    }
    ApiError::from(e)
}

async fn signed(
    srv: &Shared,
    method: &str,
    uri: &Uri,
    h: &HeaderMap,
    body: &[u8],
    first: bool,
) -> Result<Sender, ApiError> {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    verify(srv, method, pq, h, body, first).await.map_err(api)
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))
}

async fn store<T: Send + 'static>(
    srv: &Shared,
    f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let s2 = srv.clone();
    blocking(move || s2.with_store(f)).await
}

// MARK: server to server

async fn s2s_invite(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, true).await?;
    let inv: Invite = parse(&body)?;
    let out = store(&srv, move |s| receive_invite(s, &inv, &from.domain)).await?;
    Ok(Json(out))
}

async fn s2s_accept(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, false).await?;
    let b: Value = parse(&body)?;
    let (l, delegate) = store(&srv, move |s| host_accept(s, &from.domain, &b)).await?;
    let s2 = srv.clone();
    let l2 = l.clone();
    let added = blocking(move || {
        apply_as_agent(
            &s2,
            &l2.space,
            Op::MemberSet {
                account: delegate,
                role: DELEGATE_ROLE,
            },
        )
    })
    .await;
    if let Err(e) = added {
        let msg = e.1.clone();
        let id = l.id.clone();
        store(&srv, move |s| {
            set_link(s, &id, "state = 'invited', error = ?2", &[&msg])
        })
        .await?;
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("the host couldn't add your delegate: {}", e.1),
        ));
    }
    Ok(Json(json!({
        "link": l.id, "space": l.space, "state": "active", "rules": l.rules,
        "backfill": l.backfill, "backfill_from": l.backfill_from,
    })))
}

async fn s2s_decline(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, false).await?;
    let b: Value = parse(&body)?;
    store(&srv, move |s| {
        let id = b["link"].as_str().unwrap_or("");
        let l = link(s, id)?.context("not found")?;
        ensure!(l.role == "host" && l.peer == from.domain, "not found");
        ensure!(
            l.state == "invited",
            "forbidden: this invite was already used"
        );
        set_link(s, id, "state = 'declined'", &[])
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct Forwarded {
    link: String,
    events: Vec<Value>,
    #[serde(default)]
    accounts: Vec<Value>,
    #[serde(default)]
    devices: Vec<DeviceInfo>,
}

/// A partner forwards its members' events: the host checks them like its
/// own clients' (plus the shared-space rules) and orders them.
async fn s2s_events(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, false).await?;
    let req: Forwarded = parse(&body)?;
    if req.events.len() > MAX_EVENTS {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("invalid: send at most {MAX_EVENTS} events at a time"),
        ));
    }
    let s2 = srv.clone();
    let results = store(&srv, move |s| {
        let l = link(s, &req.link)?.context("not found")?;
        ensure!(l.role == "host" && l.peer == from.domain, "forbidden: no such link with {}", from.domain);
        ensure!(l.state == "active", "forbidden: the link is {}", l.state);
        let me = settings(s).domain;
        import_directory(s, &me, &from.domain, true, &req.accounts, &req.devices)?;
        let mut out = vec![];
        for v in &req.events {
            let ev: Signed = match serde_json::from_value(v.clone()) {
                Ok(e) => e,
                Err(e) => {
                    out.push(json!({"id": v.get("id").and_then(Value::as_str), "error": format!("invalid: {e}")}));
                    continue;
                }
            };
            let r = (|| -> Result<i64> {
                ensure!(!l.muted, "forbidden: {} is muted in this space", from.domain);
                ensure!(ev.event.space == l.space, "forbidden: the link is for another space");
                ensure!(
                    home_of(s, &ev.event.author)?.as_deref() == Some(from.domain.as_str()),
                    "forbidden: {} can only send its own people's events",
                    from.domain
                );
                guard::check_event(s, &ev)?;
                host_guard(s, &ev)?;
                // The same rules as for the host's own people.
                crate::community::check_event(s, &ev)?;
                crate::roles::check_event(s, &ev)?;
                crate::automod::screen(&s2, s, &ev)?;
                Ok(s.host_apply(&ev)?.seq)
            })();
            out.push(match r {
                Ok(seq) => json!({"id": ev.id, "seq": seq}),
                Err(e) => {
                    let msg = e.to_string();
                    match msg.strip_prefix("duplicate:").and_then(|n| n.parse::<i64>().ok()) {
                        Some(seq) => json!({"id": ev.id, "seq": seq, "duplicate": true}),
                        None => json!({"id": ev.id, "error": msg}),
                    }
                }
            });
        }
        Ok(out)
    })
    .await?;
    srv.notify_pub();
    Ok(Json(json!({"results": results})))
}

#[derive(Deserialize)]
struct PullQ {
    #[serde(default)]
    since: i64,
    #[serde(default)]
    limit: Option<i64>,
}

/// A partner pulls a shared space's entries by the host's seq.
async fn s2s_pull(
    State(srv): State<Shared>,
    uri: Uri,
    h: HeaderMap,
    Path(space): Path<String>,
    Query(q): Query<PullQ>,
) -> ApiResult {
    let from = signed(&srv, "GET", &uri, &h, &[], false).await?;
    let out = store(&srv, move |s| {
        let l = links_where(
            s,
            "space = ?1 AND role = 'host' AND peer = ?2 AND state = 'active'",
            &[&space, &from.domain],
        )?
        .pop()
        .context("not found")?;
        let limit = q.limit.unwrap_or(MAX_ENTRIES).clamp(1, MAX_ENTRIES);
        let (entries, next, more) =
            entries_within(s, &l, q.since.max(0), limit, crate::mesh::batch_here(s))?;
        let me = settings(s).domain;
        let (accounts, devices) = directory_for(s, &me, &entry_events(&entries))?;
        Ok(
            json!({"link": l.id, "entries": entries, "next": next, "more": more,
                  "accounts": accounts, "devices": devices}),
        )
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct Pushed {
    link: String,
    after: i64,
    #[serde(default)]
    next: i64,
    entries: Vec<Value>,
    #[serde(default)]
    accounts: Vec<Value>,
    #[serde(default)]
    devices: Vec<DeviceInfo>,
}

/// The host pushes new entries. When they don't follow on from our copy,
/// we pull instead.
async fn s2s_push(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, false).await?;
    let p: Pushed = parse(&body)?;
    if p.entries.len() as i64 > MAX_ENTRIES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid: too many entries".into(),
        ));
    }
    let id = p.link.clone();
    let l = store(&srv, move |s| {
        let l = link(s, &id)?.context("not found")?;
        ensure!(
            l.role == "partner" && l.peer == from.domain,
            "forbidden: no such link with {}",
            from.domain
        );
        ensure!(l.state == "active", "forbidden: the link is {}", l.state);
        Ok(l)
    })
    .await?;
    if p.after > l.cursor {
        let s2 = srv.clone();
        let id = l.id.clone();
        tokio::spawn(async move {
            let _ = pull(&s2, &id).await;
        });
        return Ok(Json(json!({"cursor": l.cursor, "pulling": true})));
    }
    let (n, cursor) = store(&srv, move |s| {
        apply_from_host(s, &l, &p.entries, &p.accounts, &p.devices, p.next)
    })
    .await?;
    if n > 0 {
        srv.notify_pub();
    }
    Ok(Json(json!({"cursor": cursor, "applied": n})))
}

/// One side tells the other a link changed: the host muted, unmuted or
/// removed the partner; the partner disconnected.
async fn s2s_link(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, false).await?;
    let b: Value = parse(&body)?;
    let id = b["link"].as_str().unwrap_or("").to_string();
    let state = b["state"].as_str().unwrap_or("").to_string();
    let l = store(&srv, move |s| {
        let l = link(s, &id)?.context("not found")?;
        ensure!(l.peer == from.domain, "not found");
        Ok(l)
    })
    .await?;
    let s2 = srv.clone();
    blocking(move || {
        match (l.role.as_str(), state.as_str()) {
            ("host", "disconnected") if l.state == "active" => {
                remove_company(&s2, &l, "disconnected")?;
            }
            ("partner", "removed" | "disconnected") => {
                s2.with_store(|s| {
                    s.conn()
                        .execute("DELETE FROM fed_outbox WHERE link = ?1", [&l.id])?;
                    set_link(s, &l.id, "state = 'removed'", &[])
                })?;
            }
            ("partner", "muted") => s2.with_store(|s| set_link(s, &l.id, "muted = 1", &[]))?,
            ("partner", "active") => s2.with_store(|s| set_link(s, &l.id, "muted = 0", &[]))?,
            _ => bail!("invalid: nothing to do"),
        }
        s2.with_store(|s| {
            db::audit(
                s,
                "-",
                "federation_link",
                &format!("{} {state} by {}", l.id, l.peer),
            )
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

/// A peer announces a new key; checking the request already followed the
/// signed rotation from the pinned key.
async fn s2s_key(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, "POST", &uri, &h, &body, false).await?;
    let d = from.domain.clone();
    let p = store(&srv, move |s| pinned(s, &d)).await?;
    Ok(Json(json!({"ok": true, "pinned": p.map(|p| p.key_id)})))
}

// MARK: local

async fn is_server_admin(srv: &Shared, account: &str) -> Result<bool, ApiError> {
    let a = account.to_string();
    store(srv, move |s| db::is_admin(s, &a)).await
}

async fn server_admin(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = auth(srv, h).await?;
    if !is_server_admin(srv, &a.account).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

/// What a signed-in app needs to know: whether federation is on, this
/// server's domain and key, and the federation agent's account.
async fn status(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = store(&srv, move |s| {
        let st = settings(s);
        let k = key(s)?.public();
        let agent = if st.enabled { Some(agent(s)?.0) } else { None };
        let pending: i64 = s.conn().query_row(
            "SELECT count(*) FROM fed_links WHERE role = 'partner' AND state = 'pending'",
            [],
            |r| r.get(0),
        )?;
        Ok(json!({
            "enabled": st.enabled, "domain": st.domain, "url": st.url,
            "key_id": key_id(&k), "fingerprint": k.fingerprint(), "agent": agent,
            "admin": db::is_admin(s, &a.account)?, "pending_requests": pending,
        }))
    })
    .await?;
    Ok(Json(out))
}

async fn admin_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    let out = store(&srv, |s| {
        let st = settings(s);
        let k = key(s)?.public();
        let mut peers = vec![];
        let mut q = s.conn().prepare("SELECT domain, url, key_id, company, pinned_at FROM fed_peers ORDER BY domain")?;
        for r in q.query_map([], |r| {
            Ok(json!({"domain": r.get::<_, String>(0)?, "url": r.get::<_, String>(1)?,
                      "key_id": r.get::<_, String>(2)?, "company": r.get::<_, Option<String>>(3)?,
                      "pinned_at": r.get::<_, i64>(4)?}))
        })? {
            peers.push(r?);
        }
        let mut blocks = vec![];
        let mut q = s.conn().prepare("SELECT kind, value, created_at FROM fed_blocks ORDER BY kind, value")?;
        for r in q.query_map([], |r| {
            Ok(json!({"kind": r.get::<_, String>(0)?, "value": r.get::<_, String>(1)?, "created_at": r.get::<_, i64>(2)?}))
        })? {
            blocks.push(r?);
        }
        Ok(json!({
            "enabled": st.enabled, "domain": st.domain, "url": st.url, "hosts": st.hosts,
            "rate_per_5min": st.rate_per_5min, "key_id": key_id(&k), "fingerprint": k.fingerprint(),
            "agent": if st.enabled { Some(agent(s)?.0) } else { None },
            "peers": peers, "blocks": blocks, "rotations": super::recent_rotations(s),
        }))
    })
    .await?;
    Ok(Json(out))
}

async fn admin_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    store(&srv, move |s| {
        let mut st = settings(s);
        if let Some(d) = b.get("domain").and_then(Value::as_str) {
            let d = normalize_domain(d);
            ensure!(
                d.is_empty() || valid_domain(&d),
                "invalid: {d} isn't a domain"
            );
            st.domain = d;
        }
        if let Some(u) = b.get("url").and_then(Value::as_str) {
            let u = u.trim().trim_end_matches('/').to_string();
            ensure!(
                u.is_empty() || url_ok(&u),
                "invalid: the address must start with https://"
            );
            st.url = u;
        }
        if let Some(hs) = b.get("hosts").and_then(Value::as_object) {
            st.hosts.clear();
            for (d, u) in hs {
                let (d, u) = (
                    normalize_domain(d),
                    u.as_str()
                        .unwrap_or("")
                        .trim()
                        .trim_end_matches('/')
                        .to_string(),
                );
                ensure!(
                    valid_domain(&d) && url_ok(&u),
                    "invalid: hosts maps a domain to an https address"
                );
                st.hosts.insert(d, u);
            }
        }
        if let Some(n) = b.get("rate_per_5min").and_then(Value::as_u64) {
            st.rate_per_5min = n.clamp(10, 1_000_000) as u32;
        }
        if let Some(on) = b.get("enabled").and_then(Value::as_bool) {
            if on {
                ensure!(
                    valid_domain(&st.domain),
                    "invalid: set the federation domain first"
                );
                ensure!(
                    !st.url.is_empty(),
                    "invalid: set the address partners reach this server at"
                );
                agent(s)?;
                key(s)?;
            }
            st.enabled = on;
        }
        save_settings(s, &st)?;
        db::audit(
            s,
            &me,
            "federation_settings",
            &format!("enabled={} domain={}", st.enabled, st.domain),
        )
    })
    .await?;
    admin_get(State(srv), h).await
}

async fn admin_requests(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    let out = store(&srv, |s| {
        s.conn().execute(
            "UPDATE fed_links SET state = 'expired' WHERE state IN ('pending', 'invited') AND expires_at < ?1",
            [now_ms()],
        )?;
        let mut out = vec![];
        for l in links_where(s, "role = 'partner' AND state = 'pending'", &[])? {
            let inv: Option<Invite> = l.invite.as_deref().and_then(|j| serde_json::from_str(j).ok());
            let mut v = link_json(s, &l)?;
            v["topic"] = json!(inv.as_ref().map(|i| i.topic.clone()));
            out.push(v);
        }
        Ok(json!({"requests": out}))
    })
    .await?;
    Ok(Json(out))
}

/// Our admin accepts an invite: tell the host, with our policy and our
/// delegate (the admin accepting), then copy the space.
async fn admin_accept(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    let id2 = id.clone();
    let me2 = me.clone();
    let policy: Policy = serde_json::from_value(b.get("policy").cloned().unwrap_or(json!({})))
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: policy: {e}")))?;
    let p2 = policy.clone();
    let (l, url, accounts, devices) = store(&srv, move |s| {
        let l = link(s, &id2)?.context("not found")?;
        ensure!(l.role == "partner", "not found");
        ensure!(l.state == "pending", "invalid: this request is {}", l.state);
        ensure!(
            l.expires_at.is_some_and(|e| e > now_ms()),
            "forbidden: the invite has expired"
        );
        p2.check(&l.rules)?;
        let url = pinned(s, &l.peer)?.context("no peer")?.url;
        let domain = settings(s).domain;
        let (a, d) = delegate_directory(s, &domain, &me2)?;
        Ok((l, url, a, d))
    })
    .await?;
    let body = json!({"link": l.id, "policy": policy, "delegate": me, "accounts": accounts, "devices": devices});
    send(&srv, &url, "POST", "/v1/federation/accept", Some(&body))
        .await
        .map_err(api)?;
    let pol = serde_json::to_string(&policy).unwrap_or_default();
    let (lid, me3) = (l.id.clone(), me.clone());
    store(&srv, move |s| {
        set_link(
            s,
            &lid,
            "state = 'active', policy = ?2, delegate = ?3, cursor = 0, error = NULL",
            &[&pol, &me3],
        )?;
        db::audit(s, &me3, "federation_accept", &lid)
    })
    .await?;
    let pulled = pull(&srv, &l.id).await;
    let id3 = l.id.clone();
    let mut v = store(&srv, move |s| {
        link_json(s, &link(s, &id3)?.context("not found")?)
    })
    .await?;
    v["pulled"] = json!(pulled.as_ref().ok());
    if let Err(e) = pulled {
        v["pull_error"] = json!(e.to_string());
    }
    Ok(Json(v))
}

async fn admin_decline(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    let id2 = id.clone();
    let (l, url) = store(&srv, move |s| {
        let l = link(s, &id2)?.context("not found")?;
        ensure!(
            l.role == "partner" && l.state == "pending",
            "invalid: nothing to decline"
        );
        Ok((l.clone(), pinned(s, &l.peer)?.map(|p| p.url)))
    })
    .await?;
    if let Some(u) = url {
        let _ = send(
            &srv,
            &u,
            "POST",
            "/v1/federation/decline",
            Some(&json!({"link": l.id})),
        )
        .await;
    }
    store(&srv, move |s| {
        set_link(s, &id, "state = 'declined'", &[])?;
        db::audit(s, &me, "federation_decline", &id)
    })
    .await?;
    Ok(Json(json!({"link": l.id, "state": "declined"})))
}

async fn admin_links(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    let out = store(&srv, |s| {
        let mut v = vec![];
        for l in links_where(s, "1 = 1", &[])? {
            v.push(link_json(s, &l)?);
        }
        let forks = super::forks::forks_where(s, "1 = 1", &[])?;
        Ok(json!({"links": v, "forks": forks}))
    })
    .await?;
    Ok(Json(out))
}

/// Mute, unmute or remove a partner (host), disconnect (either side), or
/// cancel an invite. Hosts: the space's admins or server admins; partners:
/// server admins.
async fn link_action(srv: &Shared, account: &str, link_id: &str, what: &str) -> ApiResult {
    let (lid, acct) = (link_id.to_string(), account.to_string());
    let (l, url, admin, manager) = store(srv, move |s| {
        let l = link(s, &lid)?.context("not found")?;
        let manager = matches!(s.role(&l.space, &acct)?.as_deref(), Some("owner" | "admin"));
        let url = pinned(s, &l.peer)?.map(|p| p.url);
        Ok((l, url, db::is_admin(s, &acct)?, manager))
    })
    .await?;
    let allowed = admin || (l.role == "host" && manager);
    if !allowed {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            if l.role == "host" {
                "forbidden: only the space's admins or server admins".into()
            } else {
                "forbidden: only server admins disconnect from another company's space".into()
            },
        ));
    }
    let tell = |state: &'static str| {
        let (srv, url, id) = (srv.clone(), url.clone(), l.id.clone());
        async move {
            if let Some(u) = url {
                if let Err(e) = send(
                    &srv,
                    &u,
                    "POST",
                    "/v1/federation/link",
                    Some(&json!({"link": id, "state": state})),
                )
                .await
                {
                    crate::admin::log(
                        "warning",
                        format!("federation: telling {u} the link is {state}: {e}"),
                    );
                }
            }
        }
    };
    let s2 = srv.clone();
    let l2 = l.clone();
    let what2 = what.to_string();
    let acct = account.to_string();
    let note = blocking(move || {
        let l = l2;
        let r = match (l.role.as_str(), what2.as_str()) {
            ("host", "mute") | ("host", "unmute") if l.state == "active" => {
                let m = what2 == "mute";
                s2.with_store(|s| set_link(s, &l.id, "muted = ?2", &[&m]))?;
                if m {
                    "muted"
                } else {
                    "active"
                }
            }
            ("host", "remove" | "disconnect") if l.state == "active" => {
                remove_company(&s2, &l, "removed")?;
                "removed"
            }
            ("host", "cancel" | "remove" | "disconnect") if l.state == "invited" => {
                s2.with_store(|s| set_link(s, &l.id, "state = 'cancelled'", &[]))?;
                "cancelled"
            }
            ("partner", "disconnect") if matches!(l.state.as_str(), "active" | "pending") => {
                s2.with_store(|s| {
                    s.conn()
                        .execute("DELETE FROM fed_outbox WHERE link = ?1", [&l.id])?;
                    set_link(s, &l.id, "state = 'disconnected'", &[])
                })?;
                "disconnected"
            }
            _ => bail!(
                "invalid: can't {what2} a {} link that is {}",
                l.role,
                l.state
            ),
        };
        s2.with_store(|s| db::audit(s, &acct, "federation_link", &format!("{} {r}", l.id)))?;
        Ok(r)
    })
    .await?;
    if note != "cancelled" {
        tell(note).await;
    }
    let id = l.id.clone();
    let v = store(srv, move |s| {
        link_json(s, &link(s, &id)?.context("not found")?)
    })
    .await?;
    Ok(Json(v))
}

async fn admin_link_action(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    link_action(&srv, &me, &id, b["do"].as_str().unwrap_or("")).await
}

async fn space_link_action(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path((space, id)): Path<(String, String)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let id2 = id.clone();
    let ok = store(&srv, move |s| {
        Ok(link(s, &id2)?.is_some_and(|l| l.space == space))
    })
    .await?;
    if !ok {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    }
    link_action(&srv, &a.account, &id, b["do"].as_str().unwrap_or("")).await
}

async fn admin_block(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    let out = store(&srv, move |s| {
        let (kind, value) = match (b["domain"].as_str(), b["key"].as_str()) {
            (Some(d), None) => {
                let d = normalize_domain(d);
                ensure!(valid_domain(&d), "invalid: {d} isn't a domain");
                ("domain", d)
            }
            (None, Some(k)) => {
                let k = k.trim().to_string();
                // A key id, or a public key whose id is blocked.
                let id = if k.starts_with("fk_") {
                    k
                } else {
                    key_id(&PublicDeviceKey::from_b64(&k)?)
                };
                ("key", id)
            }
            _ => bail!("invalid: give domain or key"),
        };
        if b["on"].as_bool().unwrap_or(true) {
            s.conn().execute(
                "INSERT OR IGNORE INTO fed_blocks(kind, value, created_at) VALUES (?1, ?2, ?3)",
                params![kind, value, now_ms()],
            )?;
        } else {
            s.conn().execute(
                "DELETE FROM fed_blocks WHERE kind = ?1 AND value = ?2",
                params![kind, value],
            )?;
        }
        db::audit(
            s,
            &me,
            "federation_block",
            &format!("{kind} {value} {}", b["on"]),
        )?;
        Ok(json!({"kind": kind, "value": value, "blocked": b["on"].as_bool().unwrap_or(true)}))
    })
    .await?;
    Ok(Json(out))
}

async fn admin_rotate(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    let (r, peers) = store(&srv, move |s| {
        let r = rotate(s)?;
        db::audit(
            s,
            &me,
            "federation_key_rotated",
            &format!("{} -> {}", r.old, r.new),
        )?;
        let mut q = s.conn().prepare("SELECT url FROM fed_peers")?;
        let peers: Vec<String> = q
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((r, peers))
    })
    .await?;
    let mut told = 0;
    for u in peers {
        if send(
            &srv,
            &u,
            "POST",
            "/v1/federation/key",
            Some(&json!({"rotation": r})),
        )
        .await
        .is_ok()
        {
            told += 1;
        }
    }
    Ok(Json(json!({"rotation": r, "peers_told": told})))
}

async fn admin_sync(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    Ok(Json(round(&srv, true).await))
}

async fn space_get(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = store(&srv, move |s| {
        ensure!(s.role(&space, &a.account)?.is_some(), "not found");
        let st = settings(s);
        let links = links_where(
            s,
            "space = ?1 AND state NOT IN ('declined', 'cancelled', 'expired')",
            &[&space],
        )?;
        let host = links
            .iter()
            .find(|l| l.role == "partner")
            .map(|l| l.peer.clone())
            .or_else(|| {
                links
                    .iter()
                    .any(|l| l.role == "host")
                    .then(|| st.domain.clone())
            });
        let mut v = vec![];
        for l in &links {
            v.push(link_json(s, l)?);
        }
        let companies: Vec<String> = links
            .iter()
            .filter(|l| l.role == "host" && l.state == "active")
            .map(|l| l.peer.clone())
            .collect();
        Ok(json!({
            "space": space, "shared": host.is_some(), "host": host,
            "role": links.first().map(|l| l.role.clone()),
            "companies": companies, "links": v, "enabled": st.enabled,
            "agent": if st.enabled { Some(agent(s)?.0) } else { None },
        }))
    })
    .await?;
    Ok(Json(out))
}

/// A space admin invites a partner domain (or company id).
async fn space_invite(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let target = b["domain"].as_str().unwrap_or("").to_string();
    let rules: Rules = serde_json::from_value(b.get("rules").cloned().unwrap_or(json!({})))
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: rules: {e}")))?;
    let mut rules = rules;
    rules.check().map_err(api)?;
    let backfill = match b["backfill"].as_str().unwrap_or("full") {
        "full" => Backfill::Full,
        "from_now" => Backfill::FromNow,
        _ => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid: backfill is full or from_now".into(),
            ))
        }
    };
    let days = b["days"].as_i64().unwrap_or(fed::INVITE_DAYS);
    let (sp, acct) = (space.clone(), a.account.clone());
    let e2ee = store(&srv, move |s| {
        let st = settings(s);
        ensure!(st.enabled, "forbidden: this server's admin hasn't turned on federation");
        ensure!(
            matches!(s.role(&sp, &acct)?.as_deref(), Some("owner" | "admin")),
            "forbidden: only the space's admins invite other companies"
        );
        ensure!(
            replica_link(s, &sp)?.is_none(),
            "forbidden: only the host of a shared space invites other companies"
        );
        let (ag, _) = agent(s)?;
        ensure!(
            matches!(s.role(&sp, &ag)?.as_deref(), Some("owner" | "admin")),
            "invalid: make the federation agent ({ag}) an admin of the space first"
        );
        let bot: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM members WHERE space = ?1 AND account = 'a_furnace')
                 OR EXISTS(SELECT 1 FROM events WHERE space = ?1 AND author = 'a_furnace')",
            [&sp],
            |r| r.get(0),
        )?;
        ensure!(
            !bot,
            "invalid: @furnace (the server's bot) has been in this space; spaces with the server's integrations can't be shared in 1.0"
        );
        // The e2ee rule is the space's own setting, not a choice.
        Ok(s.space_e2ee(&sp)?.unwrap_or(false))
    })
    .await?;
    rules.e2ee = e2ee;
    let peer = discover(&srv, &target).await.map_err(api)?;
    let (sp, acct, p2) = (space.clone(), a.account.clone(), peer.clone());
    let (inv, code) = store(&srv, move |s| {
        let st = settings(s);
        ensure!(p2.domain != st.domain, "invalid: that's this server");
        ensure!(
            !blocked(s, "domain", &p2.domain)? && !blocked(s, "key", &p2.key_id)?,
            "forbidden: {} is blocked",
            p2.domain
        );
        ensure!(
            links_where(
                s,
                "space = ?1 AND peer = ?2 AND role = 'host' AND state IN ('invited', 'active')",
                &[&sp, &p2.domain]
            )?
            .is_empty(),
            "invalid: {} is already invited to this space",
            p2.domain
        );
        pin(s, &p2)?;
        let r = make_invite(s, &sp, &acct, &p2, &rules, backfill, days)?;
        db::audit(
            s,
            &acct,
            "federation_invite",
            &format!("{} to {} for {sp}", r.0.id, p2.domain),
        )?;
        Ok(r)
    })
    .await?;
    if let Err(e) = send(
        &srv,
        &peer.url,
        "POST",
        "/v1/federation/invites",
        Some(&serde_json::to_value(&inv).unwrap_or_default()),
    )
    .await
    {
        let id = inv.id.clone();
        let msg = e.to_string();
        store(&srv, move |s| {
            set_link(s, &id, "state = 'failed', error = ?2", &[&msg])
        })
        .await?;
        let mut ae = api(e);
        ae.1 = format!("{} didn't take the invite: {}", peer.domain, ae.1);
        return Err(ae);
    }
    Ok(Json(json!({
        "link": inv.id, "state": "invited", "domain": peer.domain, "url": peer.url,
        "code": code, "expires_at": inv.expires_at, "verified": peer.verified,
        "peer_key_id": peer.key_id,
    })))
}
