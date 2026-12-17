// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTP for the hub client: the server admin's routes under
//! `/v1/admin/hub`, and what any signed-in account may ask under `/v1/hub`.

use super::*;
use crate::{auth, blocking, ApiError, ApiResult};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/hub", get(hub_get))
        .route("/v1/hub/lookup", get(lookup_route))
        .route("/v1/hub/invites", post(invite_link))
        .route("/v1/hub/invites/{code}", get(invite_resolve))
        .route("/v1/hub/push", post(push_route))
        .route("/v1/admin/hub", get(admin_get).put(admin_put))
        .route("/v1/admin/hub/publish", post(admin_publish))
        .route("/v1/admin/hub/verify", post(admin_verify))
        .route("/v1/admin/hub/report", post(admin_report))
        .route("/v1/admin/hub/sync", post(admin_sync))
}

fn api(e: anyhow::Error) -> ApiError {
    let m = e.to_string();
    if m.starts_with("offline") {
        return ApiError(StatusCode::BAD_GATEWAY, m);
    }
    ApiError::from(e)
}

async fn store<T: Send + 'static>(
    srv: &Shared,
    f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let s2 = srv.clone();
    blocking(move || s2.with_store(f)).await
}

async fn server_admin(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = auth(srv, h).await?;
    let acct = a.account.clone();
    if !store(srv, move |s| db::is_admin(s, &acct)).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

/// Anyone signed in: which hub and services are in use (apps show the
/// hub's features only when on); server admins get the full status.
async fn hub_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = store(&srv, move |s| {
        if db::is_admin(s, &a.account)? {
            return status(s);
        }
        let st = settings(s);
        Ok(json!({"url": st.url, "name": st.name, "services": st.services}))
    })
    .await?;
    Ok(Json(out))
}

async fn admin_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    Ok(Json(store(&srv, |s| status(s)).await?))
}

async fn admin_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    update_settings(&srv, &b, &me).await.map_err(api)?;
    Ok(Json(store(&srv, |s| status(s)).await?))
}

async fn admin_publish(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    publish(&srv).await.map_err(api)?;
    Ok(Json(store(&srv, |s| status(s)).await?))
}

/// Prove the domain to the hub: the first call answers the TXT record to
/// add; `{check: true}` asks the hub to look for it.
async fn admin_verify(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    let registered = store(&srv, |s| {
        Ok(state(s)["registered"].as_bool().unwrap_or(false))
    })
    .await?;
    if !registered {
        publish(&srv).await.map_err(api)?;
    }
    let check = b["check"].as_bool().unwrap_or(false);
    let out = call(
        &srv,
        "POST",
        "/verify",
        Some(&json!({"check": check})),
        Duration::from_secs(30),
    )
    .await
    .map_err(api)?;
    let o2 = out.clone();
    store(&srv, move |s| {
        set_state(s, |v| {
            v["verified"] = json!(o2["verified"].as_bool().unwrap_or(false));
            v["verified_at"] = o2["verified_at"].clone();
        })?;
        if check {
            db::audit(
                s,
                &me,
                "hub_verify_domain",
                &format!("verified={}", o2["verified"]),
            )?;
        }
        Ok(())
    })
    .await?;
    Ok(Json(out))
}

async fn admin_report(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let me = server_admin(&srv, &h).await?;
    Ok(Json(report(&srv, &b, &me).await.map_err(api)?))
}

async fn admin_sync(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    server_admin(&srv, &h).await?;
    let out = sync(&srv).await;
    let mut st = store(&srv, |s| status(s)).await?;
    st["sync"] = out;
    Ok(Json(st))
}

#[derive(Deserialize)]
struct LookupQ {
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

async fn lookup_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<LookupQ>,
) -> ApiResult {
    auth(&srv, &h).await?;
    let on = store(&srv, |s| Ok(settings(s).services.directory)).await?;
    if !on {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: the hub's directory is off on this server (hub_settings)".into(),
        ));
    }
    Ok(Json(
        lookup(&srv, q.domain.as_deref(), q.name.as_deref())
            .await
            .map_err(api)?,
    ))
}

/// A space's admins (or a server admin) get a hub link for inviting a
/// company to the space: it resolves to that company's server, or says it
/// has none yet.
async fn invite_link(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = b["space"].as_str().unwrap_or("").to_string();
    let domain = normalize_domain(b["domain"].as_str().unwrap_or(""));
    let days = b["days"]
        .as_i64()
        .unwrap_or(blastfurnace_proto::federation::INVITE_DAYS)
        .clamp(1, blastfurnace_proto::federation::MAX_INVITE_DAYS);
    let (sp, d2, acct) = (space.clone(), domain.clone(), a.account.clone());
    let (space_name, link) = store(&srv, move |s| {
        ensure!(
            settings(s).services.invites,
            "forbidden: the hub's invite links are off on this server (hub_settings)"
        );
        ensure!(valid_domain(&d2), "invalid: {d2} isn't a domain");
        let role = s.role(&sp, &acct)?;
        ensure!(
            matches!(role.as_deref(), Some("owner" | "admin")) || db::is_admin(s, &acct)?,
            "forbidden: only the space's admins invite other companies"
        );
        let name: String = s
            .conn()
            .query_row("SELECT name FROM spaces WHERE id = ?1", [&sp], |r| r.get(0))
            .optional()?
            .context("not found: no such space")?;
        let link = fed::links_where(
            s,
            "space = ?1 AND peer = ?2 AND role = 'host' AND state IN ('invited', 'active')",
            &[&sp, &d2],
        )?
        .pop()
        .map(|l| l.id);
        Ok((name, link))
    })
    .await?;
    let out = call(
        &srv,
        "POST",
        "/invites",
        Some(&json!({"to": domain, "space_name": space_name, "link": link, "days": days})),
        Duration::from_secs(20),
    )
    .await
    .map_err(api)?;
    let acct = a.account.clone();
    let code = out["code"].as_str().unwrap_or("").to_string();
    store(&srv, move |s| {
        db::audit(
            s,
            &acct,
            "hub_invite_link",
            &format!("{code} for {domain} to {space}"),
        )
    })
    .await?;
    Ok(Json(out))
}

/// What an invite link leads to: the inviting company, and the invited
/// company's server (checked) or `has_server: false`.
async fn invite_resolve(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(code): Path<String>,
) -> ApiResult {
    auth(&srv, &h).await?;
    let on = store(&srv, |s| {
        let st = settings(s);
        Ok(st.services.invites || st.services.directory)
    })
    .await?;
    if !on {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: the hub's invite links are off on this server (hub_settings)".into(),
        ));
    }
    let code: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    let mut out = call(
        &srv,
        "GET",
        &format!("/invites/{code}"),
        None,
        Duration::from_secs(20),
    )
    .await
    .map_err(api)?;
    let target = out["target"].clone();
    let checked = store(&srv, move |s| {
        Ok(match target.get("profile") {
            Some(p) if !p.is_null() => {
                let p = checked_profile(s, p)?;
                Some(found_json(&p, &target))
            }
            _ => None,
        })
    })
    .await?;
    out["has_server"] = json!(checked.is_some());
    out["server"] = checked.unwrap_or(Value::Null);
    if let Some(o) = out.as_object_mut() {
        o.remove("target");
    }
    Ok(Json(out))
}

/// A device registers its push token; only the hub's opaque handle is kept.
async fn push_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = push_register(
        &srv,
        &a.account,
        &a.device,
        b["platform"].as_str().unwrap_or(""),
        b["token"].as_str().unwrap_or(""),
    )
    .await
    .map_err(api)?;
    Ok(Json(out))
}
