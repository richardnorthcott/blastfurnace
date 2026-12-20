// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading from Microsoft Graph, carefully.
//!
//! The access token goes to Graph's own address and nowhere else: a link
//! Graph gives (the next page, a delta link) is followed only when it
//! points back at Graph, and no redirect is followed by itself. A file's
//! bytes come from a pre-authenticated address on another host; that is
//! fetched without the token, only over https and only from public
//! addresses ([`crate::outbound`]). Those addresses are as good as a
//! password, so no error here names an address, and Microsoft's own error
//! text is never passed on: only its code.
//!
//! When Microsoft asks us to wait (429, 503) we wait as long as it says,
//! up to what the caller can spare, then give up with [`Api::wait`] saying
//! how long to leave it alone.

use super::{access, graph_base, load, NeedsSignIn};
use crate::outbound::{self, Lan};
use crate::Shared;
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_proto::now_ms;
use reqwest::header::{HeaderMap, LOCATION, RETRY_AFTER};
use serde_json::Value;
use std::time::Duration;

/// The most one page of JSON may be.
const PAGE: usize = 16 << 20;
/// Redirects a download may take.
const HOPS: usize = 4;

/// An answer from Graph that wasn't the data.
#[derive(Debug, Clone)]
pub struct Api {
    pub status: u16,
    /// Microsoft's error code, letters and digits only.
    pub code: String,
    /// Where a 410 says to start again.
    pub location: Option<String>,
    /// Leave Graph alone for this many milliseconds.
    pub wait: i64,
}

impl std::fmt::Display for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = if self.code.is_empty() {
            self.status.to_string()
        } else {
            format!("{} {}", self.status, self.code)
        };
        match self.status {
            403 => write!(f, "invalid: Microsoft refused ({code}): the signed-in person can't open this, or the app wasn't given permission to read it"),
            404 => write!(f, "not found: Microsoft has nothing there that the signed-in person can open ({code})"),
            410 => write!(f, "invalid: Microsoft asked to start the listing again ({code})"),
            429 | 502..=504 => write!(f, "invalid: Microsoft is busy ({code}); it asked to be left alone for {} seconds", (self.wait / 1000).max(1)),
            _ => write!(f, "invalid: Microsoft answered {code}"),
        }
    }
}

impl std::error::Error for Api {}

/// The [`Api`] answer inside an error, if that's what it is.
pub fn api(e: &anyhow::Error) -> Option<&Api> {
    e.downcast_ref::<Api>()
}

pub struct Graph {
    srv: Shared,
    id: String,
    base: reqwest::Url,
    http: reqwest::Client,
    token: String,
    /// How much longer this caller can wait for Microsoft, in ms.
    pub patience: i64,
}

fn retry_after(h: &HeaderMap, tries: u32) -> i64 {
    h.get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
        .map(|s| s.clamp(0, 86_400) * 1000)
        .unwrap_or(2_000 << tries.min(5))
}

/// A transport error, without the address it was for.
fn lost(_: reqwest::Error) -> anyhow::Error {
    anyhow!("unreachable: Microsoft didn't answer")
}

impl Graph {
    pub async fn open(srv: &Shared, id: &str, patience: Duration) -> Result<Graph> {
        let (_, _, _, cfg, _) = srv.with_store(|s| load(s, id))?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Graph {
            srv: srv.clone(),
            id: id.to_string(),
            base: reqwest::Url::parse(&graph_base(&cfg)?)?,
            http,
            token: access(srv, id, false).await?,
            patience: patience.as_millis() as i64,
        })
    }

    /// `at` as an address at Graph: a path under `/v1.0`, or a whole link
    /// Graph gave, which must still point there.
    fn url(&self, at: &str) -> Result<reqwest::Url> {
        let bad = || anyhow!("invalid: that link doesn't point at Microsoft Graph");
        let u = if at.starts_with('/') {
            reqwest::Url::parse(&format!("{}{at}", self.base.as_str().trim_end_matches('/')))
        } else {
            reqwest::Url::parse(at)
        }
        .map_err(|_| bad())?;
        ensure!(
            u.origin() == self.base.origin()
                && u.path()
                    .strip_prefix(self.base.path())
                    .is_some_and(|p| p.starts_with('/'))
                && u.username().is_empty()
                && u.password().is_none(),
            bad()
        );
        Ok(u)
    }

    /// The path and query of a link Graph gave, for [`Graph::json`] later.
    pub fn relative(&self, link: &str) -> Result<String> {
        let u = self.url(link)?;
        let p = u.path().strip_prefix(self.base.path()).unwrap_or("");
        Ok(match u.query() {
            Some(q) => format!("{p}?{q}"),
            None => p.to_string(),
        })
    }

    /// One GET with the token: waits when asked to, and renews the token
    /// once if Graph no longer takes it. Answers 2xx and 3xx.
    async fn send(&mut self, at: &str) -> Result<reqwest::Response> {
        let url = self.url(at)?;
        let (mut tries, mut renewed) = (0, false);
        loop {
            let r = self
                .http
                .get(url.clone())
                .bearer_auth(&self.token)
                .send()
                .await
                .map_err(lost)?;
            let status = r.status().as_u16();
            match status {
                200..=399 => return Ok(r),
                401 if !renewed => {
                    renewed = true;
                    self.token = access(&self.srv, &self.id, true).await?;
                }
                401 => {
                    return Err(
                        NeedsSignIn("Microsoft no longer accepts the sign-in".into()).into(),
                    )
                }
                429 | 502..=504 => {
                    let wait = retry_after(r.headers(), tries);
                    tries += 1;
                    if tries > 8 || wait > self.patience {
                        return Err(Api {
                            status,
                            code: String::new(),
                            location: None,
                            wait,
                        }
                        .into());
                    }
                    self.patience -= wait;
                    tokio::time::sleep(Duration::from_millis(wait as u64)).await;
                }
                _ => {
                    let location = r
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let v = outbound::json_capped(r, 64 * 1024).await;
                    let code = v["error"]["code"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .filter(char::is_ascii_alphanumeric)
                        .take(60)
                        .collect();
                    return Err(Api {
                        status,
                        code,
                        location,
                        wait: 0,
                    }
                    .into());
                }
            }
        }
    }

    pub async fn json(&mut self, at: &str) -> Result<Value> {
        let r = self.send(at).await?;
        let v = outbound::json_capped(r, PAGE).await;
        ensure!(
            v.is_object(),
            "invalid: Microsoft's answer couldn't be read"
        );
        Ok(v)
    }

    /// A file's bytes: at most `max`, refused past that, or cut there with
    /// `cut`.
    pub async fn download(
        &mut self,
        drive: &str,
        item: &str,
        max: usize,
        cut: bool,
    ) -> Result<Vec<u8>> {
        let at = format!("{}/content", super::sharepoint::item_path(drive, item)?);
        let mut r = self.send(&at).await?;
        let dev = cfg!(debug_assertions);
        let none = Lan::default();
        for _ in 0..HOPS {
            if !r.status().is_redirection() {
                break;
            }
            let to = r
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| r.url().join(v).ok())
                .ok_or_else(|| anyhow!("invalid: Microsoft sent the download nowhere"))?;
            // Another host: checked, and without the token.
            let refused =
                || anyhow!("forbidden: Microsoft sent the download to an address we don't follow");
            let to = outbound::check_url(to.as_str(), dev, &none).map_err(|_| refused())?;
            let http = outbound::client(&to, dev, &none, Duration::from_secs(120))
                .await
                .map_err(|_| refused())?;
            r = http.get(to).send().await.map_err(lost)?;
        }
        let status = r.status().as_u16();
        if status != 200 {
            let wait = if matches!(status, 429 | 502..=504) {
                retry_after(r.headers(), 2)
            } else {
                0
            };
            return Err(Api {
                status,
                code: "download".into(),
                location: None,
                wait,
            }
            .into());
        }
        if !cut && r.content_length().is_some_and(|n| n > max as u64) {
            bail!("too big: the file is over {max} bytes");
        }
        let mut out = vec![];
        while let Some(c) = r.chunk().await.map_err(lost)? {
            let room = max - out.len();
            if c.len() > room {
                ensure!(cut, "too big: the file is over {max} bytes");
                out.extend_from_slice(&c[..room]);
                break;
            }
            out.extend_from_slice(&c);
        }
        Ok(out)
    }
}

/// When a busy answer says to come back, as a time.
pub fn not_before(e: &anyhow::Error) -> Option<i64> {
    api(e).filter(|a| a.wait > 0).map(|a| now_ms() + a.wait)
}
