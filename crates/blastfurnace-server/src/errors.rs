// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every error answer under `/v1/` is JSON `{"error": "…"}` (spec §8.2).
//!
//! Handlers answer with [`crate::ApiError`], which already is. This catches
//! the rest: the framework's own refusals before a handler runs (a body that
//! isn't JSON, a missing member, an unknown op kind, a missing content type,
//! a body over the limit, an unknown path or method), which axum answers in
//! plain text or with no body.

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;

/// Middleware: turns a plain-text or empty error answer to a `/v1/` call
/// into the JSON error shape. JSON and HTML answers pass unchanged.
pub async fn json_errors(req: Request, next: Next) -> Response {
    let api = req.uri().path().starts_with("/v1/");
    let res = next.run(req).await;
    let status = res.status();
    if !api || !(status.is_client_error() || status.is_server_error()) {
        return res;
    }
    let ct = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !(ct.is_empty() || ct.starts_with("text/plain")) {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let bytes = to_bytes(body, 64 * 1024).await.unwrap_or_default();
    let (status, error) = shape(status, String::from_utf8_lossy(&bytes).trim());
    parts.status = status;
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = serde_json::json!({ "error": error }).to_string();
    Response::from_parts(parts, Body::from(body))
}

/// The status and error text for a framework refusal. A JSON body that
/// doesn't fit the request (axum's 422) is a malformed request: 400.
fn shape(status: StatusCode, text: &str) -> (StatusCode, String) {
    let classed = |class: &str| {
        if text.is_empty() {
            class.to_string()
        } else {
            format!("{class}: {text}")
        }
    };
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            (StatusCode::BAD_REQUEST, classed("invalid"))
        }
        StatusCode::UNSUPPORTED_MEDIA_TYPE | StatusCode::PAYLOAD_TOO_LARGE => {
            (status, classed("invalid"))
        }
        StatusCode::METHOD_NOT_ALLOWED => (status, "invalid: method not allowed".into()),
        StatusCode::NOT_FOUND if text.is_empty() => (status, "not found".into()),
        _ if text.is_empty() => (
            status,
            status.canonical_reason().unwrap_or("error").to_lowercase(),
        ),
        _ => (status, text.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert_eq!(
            shape(StatusCode::UNPROCESSABLE_ENTITY, "Failed to deserialize"),
            (
                StatusCode::BAD_REQUEST,
                "invalid: Failed to deserialize".into()
            )
        );
        assert_eq!(
            shape(StatusCode::NOT_FOUND, ""),
            (StatusCode::NOT_FOUND, "not found".into())
        );
        assert_eq!(
            shape(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Expected request with `Content-Type: application/json`"
            )
            .0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        assert_eq!(
            shape(StatusCode::INTERNAL_SERVER_ERROR, "").1,
            "internal server error"
        );
    }

    #[test]
    fn every_limit_is_429_with_retry_after() {
        use axum::response::IntoResponse;
        for msg in [
            "slow down",
            "slow down: too many requests; try again later",
            "slow down: 60 answers an hour each",
        ] {
            let e = crate::ApiError::from(anyhow::anyhow!("{msg}"));
            assert_eq!(e.0, StatusCode::TOO_MANY_REQUESTS, "{msg}");
            let r = e.into_response();
            assert_eq!(r.headers()[header::RETRY_AFTER], "60");
            assert_eq!(r.headers()[header::CONTENT_TYPE], "application/json");
        }
        let e = crate::ApiError::from(anyhow::anyhow!("invalid: no"));
        assert_eq!(e.0, StatusCode::BAD_REQUEST);
    }
}
