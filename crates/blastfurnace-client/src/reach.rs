// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Ways to the server (feature `reach`): its public address and its one on
//! a Tailscale network. The session keeps the address it signed in at, as
//! the server's name here; requests go by whichever way works, or only by
//! the one the person chose for this device (`reach_use`).
//!
//! Another way is used only if the server itself named it to this
//! signed-in device, it is `https://` (its certificate proves the name),
//! and what answers there gives the company id this server gave.

use crate::{Client, Session};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Meta: `{server, ways: [{via, url, scope}], company, use}`.
const WAYS: &str = "reach";
/// Meta: when the ways were last asked for.
const ASKED: &str = "reach_at";
const EVERY_MS: i64 = 3_600_000;
/// How often a device on another way looks whether its own works again.
const RETURN: Duration = Duration::from_secs(300);

/// The way requests take now.
#[derive(Debug, Clone)]
pub(crate) struct Route {
    server: String,
    url: String,
    since: Instant,
}

fn trim(u: &str) -> &str {
    u.trim_end_matches('/')
}

/// Whether an address is on a Tailscale network.
pub(crate) fn on_tailnet(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let host = rest.split(['/', ':']).next().unwrap_or("");
    host.to_ascii_lowercase().ends_with(".ts.net")
}

/// Whether an address works only on the machine itself.
fn here_only(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    rest.starts_with("127.") || rest.starts_with("localhost") || rest.starts_with("[::1]")
}

/// Why an address can't be reached, in words a person can act on.
pub(crate) fn unreachable(url: &str) -> &'static str {
    if on_tailnet(url) {
        "offline: can't reach the server. It is on a Tailscale network: check that Tailscale is connected on this device"
    } else {
        "offline: can't reach the server"
    }
}

impl Client {
    /// `server`, or the way that stands for it now.
    pub(crate) fn way(&self, server: &str) -> String {
        match self.route.lock() {
            Ok(r) => match &*r {
                Some(r) if r.server == trim(server) => r.url.clone(),
                _ => trim(server).to_string(),
            },
            Err(_) => trim(server).to_string(),
        }
    }

    fn set_way(&self, server: &str, url: &str) {
        if let Ok(mut r) = self.route.lock() {
            *r = (trim(server) != trim(url)).then(|| Route {
                server: trim(server).into(),
                url: trim(url).into(),
                since: Instant::now(),
            });
        }
    }

    fn ways(&self, server: &str) -> Value {
        self.with_store(|s| s.meta_get(WAYS))
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .filter(|v| v["server"] == trim(server))
            .unwrap_or(Value::Null)
    }

    /// Takes up the way the person chose for this device, after a start.
    pub(crate) fn resume_way(&self, sess: &Session) {
        let v = self.ways(&sess.server);
        if let Some(u) = v["use"].as_str().and_then(|w| url_of(&v, w)) {
            if self.way(&sess.server) != trim(&u) {
                self.set_way(&sess.server, &u);
            }
        }
    }

    /// Whether two addresses are this session's server.
    pub(crate) fn same_server(&self, sess: &Session, other: &str) -> bool {
        trim(&sess.server) == trim(other)
            || self.ways(&sess.server)["ways"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|w| w["url"].as_str().is_some_and(|u| trim(u) == trim(other)))
    }

    /// Asks the server for its ways and keeps them.
    pub(crate) fn refresh_ways(&self, sess: &Session) -> Result<Value> {
        let v = self.get(sess, "/v1/reach", Duration::from_secs(15))?;
        // Kept from the first time: a changed company is another server.
        let old = self.ways(&sess.server);
        let company = match old["company"].as_str() {
            Some(c) => json!(c),
            None => json!(self.company_at(&self.way(&sess.server))),
        };
        let keep = json!({"server": trim(&sess.server), "ways": v["ways"], "company": company, "use": old["use"]});
        self.with_store(|s| s.meta_set(WAYS, &keep.to_string()))?;
        self.resume_way(sess);
        Ok(v)
    }

    /// [`Self::refresh_ways`], once an hour. An older server has none.
    pub(crate) fn refresh_ways_if_due(&self, sess: &Session) {
        let now = blastfurnace_proto::now_ms();
        let due = self
            .with_store(|s| s.meta_get(ASKED))
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .is_none_or(|t| now - t > EVERY_MS);
        if due && !self.is_server_side() {
            let _ = self.with_store(|s| s.meta_set(ASKED, &now.to_string()));
            let _ = self.refresh_ways(sess);
        }
    }

    fn company_at(&self, url: &str) -> Option<String> {
        let h = reqwest::blocking::Client::builder()
            .timeout(crate::net::patient(Duration::from_secs(4)))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        crate::discover::probe(&h, url)?.1.map(|r| r.id)
    }

    /// Whether this server answers at `url`.
    fn answers(&self, known: &Value, url: &str) -> bool {
        crate::normalize_server(url).is_ok()
            && known["company"].is_string()
            && self.company_at(url).as_deref() == known["company"].as_str()
    }

    /// The server can't be reached the way things are: takes another way
    /// that works. True if it did.
    pub(crate) fn switch_way(&self, sess: &Session) -> bool {
        let v = self.ways(&sess.server);
        if self.is_server_side() || v["use"].is_string() {
            return false;
        }
        let now = self.way(&sess.server);
        let mut all = vec![trim(&sess.server).to_string()];
        all.extend(
            v["ways"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|w| w["url"].as_str().map(|u| trim(u).to_string())),
        );
        all.retain(|u| *u != now);
        all.dedup();
        for u in all {
            if self.answers(&v, &u) {
                self.set_way(&sess.server, &u);
                return true;
            }
        }
        false
    }

    /// Goes back to the session's own address once it works again.
    pub(crate) fn return_way(&self, sess: &Session) {
        let due = match self.route.lock() {
            Ok(mut r) => match &mut *r {
                Some(r) if r.since.elapsed() > RETURN => {
                    r.since = Instant::now();
                    true
                }
                _ => false,
            },
            Err(_) => false,
        };
        let v = self.ways(&sess.server);
        if due && !v["use"].is_string() && self.answers(&v, &sess.server) {
            self.set_way(&sess.server, &sess.server);
        }
    }
}

fn url_of(v: &Value, via: &str) -> Option<String> {
    v["ways"].as_array()?.iter().find(|w| w["via"] == via)?["url"]
        .as_str()
        .map(|u| trim(u).to_string())
}

/// `reach`: the server's ways and the one this device takes.
pub(crate) fn show(c: &Client, sess: &Session) -> Result<Value> {
    let (mut out, fresh) = match c.refresh_ways(sess) {
        Ok(v) => (v, true),
        Err(e) if e.to_string().starts_with("offline") => (c.ways(&sess.server), false),
        Err(e) if e.to_string().starts_with("not found") => {
            bail!("this server doesn't tell its addresses yet; it needs an update")
        }
        Err(e) => return Err(e),
    };
    let known = c.ways(&sess.server);
    let now = c.way(&sess.server);
    let via = out["ways"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["url"].as_str().is_some_and(|u| trim(u) == now))
        .map_or(Value::Null, |w| w["via"].clone());
    if !out.is_object() {
        out = json!({"ways": []});
    }
    if let Some(o) = out.as_object_mut() {
        for k in ["server", "company"] {
            o.remove(k);
        }
    }
    out["use"] = known["use"].as_str().map_or(json!("auto"), |u| json!(u));
    out["now"] = json!({"url": now, "via": via});
    out["fresh"] = json!(fresh);
    Ok(out)
}

/// `reach_use`: the way this device takes: `auto`, or only one.
pub(crate) fn choose(c: &Client, sess: &Session, via: &str) -> Result<Value> {
    ensure!(
        matches!(via, "auto" | "public" | "tailscale"),
        "invalid: via is auto, public or tailscale"
    );
    let _ = c.refresh_ways(sess);
    let mut v = c.ways(&sess.server);
    if via == "auto" {
        if v.is_object() {
            v["use"] = Value::Null;
            c.with_store(|s| s.meta_set(WAYS, &v.to_string()))?;
        }
        c.set_way(&sess.server, &sess.server);
        return show(c, sess);
    }
    let url = url_of(&v, via).with_context(|| {
        if via == "tailscale" {
            "invalid: this server isn't on a Tailscale network now"
        } else {
            "invalid: this server has no such address"
        }
    })?;
    // Checked first, so a choice can't cut the device off.
    if !c.answers(&v, &url) {
        bail!("{}", unreachable(&url));
    }
    v["use"] = json!(via);
    c.with_store(|s| s.meta_set(WAYS, &v.to_string()))?;
    c.set_way(&sess.server, &url);
    show(c, sess)
}

/// The address to hand to another device or agent: `via`, or the one the
/// server would choose; the session's own where the server doesn't say.
pub(crate) fn address(c: &Client, sess: &Session, via: Option<&str>) -> Result<String> {
    let via = via.unwrap_or("auto");
    ensure!(
        matches!(via, "auto" | "public" | "tailscale"),
        "invalid: via is auto, public or tailscale"
    );
    if via == "auto" {
        // Signed in on the server's own machine: that address leads nowhere
        // for anyone else.
        if here_only(&sess.server) {
            if let Ok(v) = c.refresh_ways(sess) {
                let best = v["default"].as_str().and_then(|w| url_of(&v, w));
                if let Some(u) = best.filter(|u| !here_only(u)) {
                    return Ok(u);
                }
            }
        }
        return Ok(trim(&sess.server).to_string());
    }
    let v = c.refresh_ways(sess)?;
    url_of(&v, via).with_context(|| {
        if via == "tailscale" {
            "invalid: this server isn't on a Tailscale network now".to_string()
        } else {
            "invalid: this server's only address is on its Tailscale network".to_string()
        }
    })
}
