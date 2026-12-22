// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How large a request may be and how slowly it may come. A body is held
//! in memory before its signature or session is checked, so the admin's
//! limit for files is only for the routes that take files, and one that
//! stops coming is given up.
//!
//! On those routes the large limit is only for someone the server knows
//! before it reads a byte of the body: a signed-in person, app or
//! integration token. The two that strangers call (forge webhooks at
//! `/hooks/{id}`, and the mail relay's `/v1/mail/inbound` and
//! `/v1/mail/status`, whose signatures cover the body) get it only for a
//! hook that exists, or once project mail is set up and the relay sends
//! its secret as a bearer token (or, as older relays do, only a signature
//! header). Bodies whose sender can't be checked before they are read are
//! taken only a few at a time ([`STRANGERS_AT_ONCE`]); everyone else
//! gets [`SMALL`]. Mail's limit is project mail's own largest message
//! (`max_bytes`), not the upload limit.

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rusqlite::OptionalExtension;
use std::future::Future;
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::{Instant, Sleep};

/// Signing in, and other things strangers ask.
const SMALL: usize = 64 * 1024;
/// Everything but files.
const USUAL: usize = 8 * 1024 * 1024;
/// How long a body may go without a byte.
const QUIET: Duration = Duration::from_secs(30);
/// The largest forge webhook (GitHub sends at most 25 MB).
const HOOK_MAX: usize = 32 * 1024 * 1024;
/// Room over project mail's own largest message, so one just over it
/// still gets a bounce rather than a bare refusal.
const MAIL_SLACK: usize = 1024 * 1024;
/// Large bodies whose sender can only be checked after reading them, read
/// at once server-wide: forge webhooks, and relayed mail signed but
/// without the relay's bearer secret.
pub const STRANGERS_AT_ONCE: usize = 4;
static HOOK_SLOTS: Semaphore = Semaphore::const_new(STRANGERS_AT_ONCE);
static MAIL_SLOTS: Semaphore = Semaphore::const_new(STRANGERS_AT_ONCE);

/// Who may send a large body on a route for files.
#[derive(Debug, PartialEq)]
enum Caller<'a> {
    /// A forge's webhook for hook `id`.
    Hook(&'a str),
    /// The mail relay.
    Mail,
    /// Anyone else: they must be signed in.
    SignedIn,
}

fn caller_of(path: &str) -> Caller<'_> {
    if let Some(id) = path.strip_prefix("/hooks/") {
        return Caller::Hook(id.trim_end_matches('/'));
    }
    if matches!(path, "/v1/mail/inbound" | "/v1/mail/status") {
        return Caller::Mail;
    }
    Caller::SignedIn
}

const FILES: &[&str] = &["/v1/files", "/v1/mail/", "/v1/smelter", "/hooks/"];

fn is_for_files(path: &str) -> bool {
    FILES.iter().any(|p| path.starts_with(p))
}

fn limit_for(path: &str, files: usize) -> usize {
    const STRANGERS: &[&str] = &[
        "/v1/login",
        "/v1/register",
        "/v1/dht",
        "/oauth/register",
        "/oauth/authorize",
        "/oauth/token",
    ];
    if STRANGERS.contains(&path) {
        SMALL.min(files)
    } else if is_for_files(path) {
        files
    } else {
        USUAL.min(files)
    }
}

/// Middleware: the limits above. `files` is the admin's upload limit.
pub async fn limits(srv: crate::Shared, files: usize, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut limit = limit_for(&path, files);
    let mut _slot = None;
    if is_for_files(&path) {
        let (known, cap, slots) = match caller_of(&path) {
            Caller::Hook(id) => {
                let id = id.to_string();
                let found = srv
                    .with_store(|s| {
                        Ok(s.conn()
                            .query_row("SELECT 1 FROM srv_hooks WHERE id = ?1", [&id], |_| Ok(()))
                            .optional()?
                            .is_some())
                    })
                    .unwrap_or(false);
                (found, HOOK_MAX, Some(&HOOK_SLOTS))
            }
            Caller::Mail => {
                let (secret, max) = srv
                    .with_store(|s| {
                        let st = crate::mail::settings(s);
                        let k = crate::tuyeres::email_channel(&srv, s)?
                            .map(|(_, k)| k)
                            .filter(|k| !k.is_empty());
                        Ok((k, st.max_bytes as usize))
                    })
                    .unwrap_or((None, 0));
                let bearer = crate::bearer(req.headers());
                let cap = if path.ends_with("/status") {
                    4 * 1024 * 1024
                } else {
                    max + MAIL_SLACK
                };
                match (secret, bearer) {
                    (None, _) => (false, 0, None),
                    // The relay's own secret: known before the body.
                    (Some(k), Some(b)) => {
                        use subtle::ConstantTimeEq;
                        (bool::from(k.as_bytes().ct_eq(b.as_bytes())), cap, None)
                    }
                    // Only a signature over the body: taken, a few at a time.
                    (Some(_), None) => (
                        req.headers().contains_key("x-blastfurnace-signature"),
                        cap,
                        Some(&MAIL_SLOTS),
                    ),
                }
            }
            Caller::SignedIn => {
                let ok = crate::bearer(req.headers()).is_some()
                    && (crate::integrations::upload_account(&srv, req.headers())
                        .await
                        .is_ok()
                        || crate::auth(&srv, req.headers()).await.is_ok());
                (ok, files, None)
            }
        };
        if !known {
            limit = SMALL.min(files);
        } else {
            limit = cap;
            if let Some(slots) = slots {
                match slots.try_acquire() {
                    Ok(p) => _slot = Some(p),
                    Err(_) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [("retry-after", "10")],
                            "busy: try again in a moment",
                        )
                            .into_response()
                    }
                }
            }
        }
    }
    DefaultBodyLimit::max(limit).apply(&mut req);
    let (parts, body) = req.into_parts();
    let body = match body.is_end_stream() {
        true => body,
        false => Body::new(Patient {
            body,
            until: Box::pin(tokio::time::sleep(QUIET)),
        }),
    };
    next.run(Request::from_parts(parts, body)).await
}

/// A body that fails when nothing of it comes for [`QUIET`].
struct Patient {
    body: Body,
    until: Pin<Box<Sleep>>,
}

impl HttpBody for Patient {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        if let Poll::Ready(f) = Pin::new(&mut self.body).poll_frame(cx) {
            self.until.as_mut().reset(Instant::now() + QUIET);
            return Poll::Ready(f);
        }
        ready!(self.until.as_mut().poll(cx));
        Poll::Ready(Some(Err(axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the request stopped coming",
        )))))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strangers_are_told_apart() {
        assert_eq!(caller_of("/hooks/h_1"), Caller::Hook("h_1"));
        assert_eq!(caller_of("/v1/mail/inbound"), Caller::Mail);
        assert_eq!(caller_of("/v1/mail/status"), Caller::Mail);
        assert_eq!(caller_of("/v1/mail/send"), Caller::SignedIn);
        assert_eq!(caller_of("/v1/smelter/uploads"), Caller::SignedIn);
    }

    #[test]
    fn only_routes_for_files_take_large_requests() {
        let gb = 1 << 30;
        assert_eq!(limit_for("/v1/login", gb), SMALL);
        assert_eq!(limit_for("/v1/events", gb), USUAL);
        assert_eq!(limit_for("/v1/files/uploads", gb), gb);
        // Never more than the admin's own limit.
        assert_eq!(limit_for("/v1/events", 1 << 20), 1 << 20);
    }

    struct Never;
    impl HttpBody for Never {
        type Data = Bytes;
        type Error = axum::Error;
        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
            Poll::Pending
        }
    }

    #[tokio::test]
    async fn a_body_that_stops_coming_is_given_up() {
        let b = Body::new(Patient {
            body: Body::new(Never),
            until: Box::pin(tokio::time::sleep(Duration::from_millis(20))),
        });
        assert!(axum::body::to_bytes(b, 100).await.is_err());
    }
}
