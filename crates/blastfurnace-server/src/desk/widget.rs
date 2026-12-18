// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Counter's page, its embeddable widget and its JavaScript client
//! (feature `counter.widget`).
//!
//! A site embeds the desk with one tag, `<script src=".../desk/{slug}/widget.js">`.
//! The script runs only on the origins a space admin listed
//! (`widget_origins`); it opens the desk's page (`/desk/{slug}?embed=1`) in
//! a frame. That page may be framed only by those origins (CSP
//! `frame-ancestors`), and talks to the site only by `postMessage`, to the
//! one origin that framed it, checking sender and origin both ways. The
//! public API answers CORS requests from the same origins. No cookies.

use super::desk_by_slug;
use crate::{blocking, Shared};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Value};

/// A widget origin, tidied: `https://host[:port]`, or `http://localhost`
/// (or 127.0.0.1) for development. None if it isn't one.
pub fn origin(o: &str) -> Option<String> {
    let o = o.trim().trim_end_matches('/').to_ascii_lowercase();
    let rest = if let Some(r) = o.strip_prefix("https://") {
        r
    } else {
        let r = o.strip_prefix("http://")?;
        let host = r.split(':').next().unwrap_or("");
        if host != "localhost" && host != "127.0.0.1" {
            return None;
        }
        r
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host
            .split('.')
            .all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-'))
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    (host_ok && port_ok).then_some(o)
}

/// The tag to paste, when the desk has widget origins.
pub fn snippet(public_url: &str, slug: &str, cfg: &super::DeskConfig) -> Value {
    if cfg.widget_origins.is_empty() {
        return Value::Null;
    }
    let src = format!("{}/desk/{slug}/widget.js", public_url.trim_end_matches('/'));
    json!({
        "script": src,
        "snippet": format!("<script src=\"{src}\" async></script>"),
        "origins": cfg.widget_origins,
    })
}

fn safe_slug(slug: &str) -> String {
    slug.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(40)
        .collect()
}

/// A JSON list of origins, safe inside a script.
fn origins_js(o: &[String]) -> String {
    serde_json::to_string(o)
        .unwrap_or_else(|_| "[]".into())
        .replace('<', "\\u003c")
}

async fn origins_of(srv: &Shared, slug: &str) -> Option<Vec<String>> {
    let srv = srv.clone();
    let slug = slug.to_string();
    blocking(move || {
        srv.with_store(|s| Ok(desk_by_slug(s, &slug).ok().map(|(_, c)| c.widget_origins)))
    })
    .await
    .ok()
    .flatten()
}

fn request_origin(h: &HeaderMap) -> Option<String> {
    h.get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase())
}

/// CORS for the public desk API: only the desk's widget origins, no
/// credentials.
pub async fn cors(State(srv): State<Shared>, req: Request, next: Next) -> Response {
    let Some(origin) = request_origin(req.headers()) else {
        return next.run(req).await;
    };
    let slug = req.uri().path().split('/').nth(4).unwrap_or("").to_string();
    let allowed = origins_of(&srv, &slug)
        .await
        .is_some_and(|o| o.contains(&origin));
    let allow = |h: &mut HeaderMap| {
        if let Ok(v) = HeaderValue::from_str(&origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        h.insert(header::VARY, HeaderValue::from_static("origin"));
    };
    if req.method() == Method::OPTIONS {
        if !allowed {
            return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
        }
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        allow(h);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type, x-counter-token, x-counter-customer"),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
        return r;
    }
    let mut r = next.run(req).await;
    if allowed {
        allow(r.headers_mut());
    }
    r
}

#[derive(Deserialize)]
pub struct PageQ {
    #[serde(default)]
    embed: Option<String>,
}

/// The desk's page; with `?embed=1`, the page for the widget's frame.
pub async fn page(
    State(srv): State<Shared>,
    Path(slug): Path<String>,
    Query(q): Query<PageQ>,
) -> Response {
    let safe = safe_slug(&slug);
    let embed = q.embed.is_some();
    let origins = if embed {
        origins_of(&srv, &safe).await.unwrap_or_default()
    } else {
        vec![]
    };
    let ancestors = if origins.is_empty() {
        "'none'".to_string()
    } else {
        origins.join(" ")
    };
    let nonce = hex::encode(&blastfurnace_proto::random_key()[..16]);
    let csp = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; img-src 'self'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors {ancestors}"
    );
    let html = include_str!("../desk.html")
        .replace("{{SLUG}}", &safe)
        .replace("{{NONCE}}", &nonce)
        .replace("{{EMBED}}", if embed { "true" } else { "false" })
        .replace("{{ORIGINS}}", &origins_js(&origins));
    let mut r = Html(html).into_response();
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn js(body: String, origin: Option<&str>) -> Response {
    let mut r = (StatusCode::OK, body).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Some(o) = origin.and_then(|o| HeaderValue::from_str(o).ok()) {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
    }
    h.insert(header::VARY, HeaderValue::from_static("origin"));
    r
}

/// The widget script: only for a desk with widget origins, and, when the
/// request says where it comes from, only for those origins.
pub async fn script(State(srv): State<Shared>, Path(slug): Path<String>, h: HeaderMap) -> Response {
    let safe = safe_slug(&slug);
    let origins = origins_of(&srv, &safe).await.unwrap_or_default();
    if origins.is_empty() {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let from = request_origin(&h);
    if let Some(o) = &from {
        if !origins.contains(o) {
            return (StatusCode::FORBIDDEN, "this site may not embed this desk").into_response();
        }
    }
    let body = include_str!("widget.js")
        .replace("{{SLUG}}", &safe)
        .replace("{{ORIGINS}}", &origins_js(&origins));
    js(body, from.as_deref())
}

/// The JavaScript client for the public API.
pub async fn sdk_script(Path(slug): Path<String>) -> Response {
    js(
        include_str!("sdk.js").replace("{{SLUG}}", &safe_slug(&slug)),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert_eq!(
            origin("https://WWW.Example.com/").as_deref(),
            Some("https://www.example.com")
        );
        assert_eq!(
            origin("https://shop.example.com:8443").as_deref(),
            Some("https://shop.example.com:8443")
        );
        assert_eq!(
            origin("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        for bad in [
            "http://example.com",
            "https://example.com/path",
            "https://exa mple.com",
            "javascript:alert(1)",
            "https://",
            "https://example.com:port",
            "*",
        ] {
            assert_eq!(origin(bad), None, "{bad}");
        }
        assert!(!origins_js(&["https://a.example</script>".into()]).contains('<'));
    }
}
