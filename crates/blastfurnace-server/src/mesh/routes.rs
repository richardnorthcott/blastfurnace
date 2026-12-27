// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTP for carriers: the server admin's routes under
//! `/v1/admin/carriers`.

use super::*;
use crate::{auth, blocking, ApiError, ApiResult};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/carriers", get(admin_get))
        .route("/v1/admin/carriers/card", get(admin_card))
        .route("/v1/admin/carriers/peers", post(admin_peer))
        .route("/v1/admin/carriers/settings/{carrier}", put(admin_put))
}

async fn admin<T: Send + 'static>(
    srv: &Shared,
    h: &HeaderMap,
    f: impl FnOnce(&Shared, &str) -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let me = auth(srv, h).await?.account;
    let srv = srv.clone();
    blocking(move || {
        ensure!(
            srv.with_store(|s| db::is_admin(s, &me))?,
            "forbidden: server admins only"
        );
        f(&srv, &me)
    })
    .await
}

async fn admin_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h, |_, _| Ok(())).await?;
    carrier::refresh(&srv).await;
    let out = admin(&srv, &h, |srv, _| srv.with_store(|s| status(srv, s))).await?;
    Ok(Json(out))
}

async fn admin_put(
    State(srv): State<Shared>,
    Path(name): Path<String>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> ApiResult {
    admin(&srv, &h, move |srv, me| update_settings(srv, &name, &b, me)).await?;
    carrier::refresh(&srv).await;
    let out = blocking(move || srv.with_store(|s| status(&srv, s))).await?;
    Ok(Json(out))
}

/// The card to hand to another server's admin.
async fn admin_card(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let c = admin(&srv, &h, |srv, _| srv.with_store(|s| Ok(card(srv, s)))).await?;
    let c = c.ok_or_else(|| {
        ApiError(
            StatusCode::CONFLICT,
            "invalid: no carrier that receives is running; turn one on with carrier_settings"
                .into(),
        )
    })?;
    let print = PublicDeviceKey::from_b64(&c.key)
        .map(|k| k.fingerprint())
        .unwrap_or_default();
    Ok(Json(json!({"card": c, "fingerprint": print})))
}

async fn admin_peer(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let out = admin(&srv, &h, move |srv, me| {
        let card = match &b["card"] {
            Value::String(s) => serde_json::from_str(s).context("invalid: not a contact card")?,
            v => v.clone(),
        };
        add_peer(srv, &card, me)
    })
    .await?;
    Ok(Json(out))
}
