// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How large a request may be and how slowly it may come. A body is held
//! in memory before its signature or session is checked, so the admin's
//! limit for files is only for the routes that take files, and one that
//! stops coming is given up.

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{DefaultBodyLimit, Request};
use axum::middleware::Next;
use axum::response::Response;
use std::future::Future;
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use std::time::Duration;
use tokio::time::{Instant, Sleep};

/// Signing in, and other things strangers ask.
const SMALL: usize = 64 * 1024;
/// Everything but files.
const USUAL: usize = 8 * 1024 * 1024;
/// How long a body may go without a byte.
const QUIET: Duration = Duration::from_secs(30);

fn limit_for(path: &str, files: usize) -> usize {
    const STRANGERS: &[&str] = &[
        "/v1/login",
        "/v1/register",
        "/v1/dht",
        "/oauth/register",
        "/oauth/authorize",
        "/oauth/token",
    ];
    const FILES: &[&str] = &["/v1/files", "/v1/mail/", "/v1/smelter", "/hooks/"];
    if STRANGERS.contains(&path) {
        SMALL.min(files)
    } else if FILES.iter().any(|p| path.starts_with(p)) {
        files
    } else {
        USUAL.min(files)
    }
}

/// Middleware: the limits above. `files` is the admin's upload limit.
pub async fn limits(files: usize, mut req: Request, next: Next) -> Response {
    DefaultBodyLimit::max(limit_for(req.uri().path(), files)).apply(&mut req);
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
