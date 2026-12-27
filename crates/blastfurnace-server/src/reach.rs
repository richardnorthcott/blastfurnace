// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The addresses this server answers at (feature `reach`): its public one
//! and, on a Tailscale network, its tailnet one. Invites, pairing codes and
//! connector addresses can be made for either (`via`), and a signed-in
//! device learns both, so it can go on by the one that works.
//!
//! The tailnet's name is told only to people and agents of this server,
//! not to accounts made from a community's join link.

use crate::{auth, blocking, ApiResult, Server, Shared};
use anyhow::{bail, Result};
use axum::extract::State;
use axum::http::{header, HeaderMap, Uri};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

/// How the server stands on its Tailscale network.
#[derive(Debug, Clone, Default)]
pub struct Tailnet {
    /// `https://NAME.TAILNET.ts.net:PORT`, while it answers there.
    pub url: Option<String>,
    /// `on`, `off` (switched off), or why not: `not_installed`,
    /// `not_connected`, `no_name`, `no_certificates`, `failed`.
    pub state: String,
    /// The reason in words, for admins.
    pub detail: String,
}

/// What an admin does about a state.
fn fix(state: &str) -> Option<&'static str> {
    Some(match state {
        "off" => "Turn Tailscale on in the server's network settings, then restart the server.",
        "not_installed" => "Install Tailscale on the server's machine and sign in to your network.",
        "not_connected" => "Open Tailscale on the server's machine and connect it.",
        "no_name" => "Turn on MagicDNS in Tailscale's admin console, on the DNS page.",
        "no_certificates" => {
            "Turn on HTTPS certificates in Tailscale's admin console, on the DNS page."
        }
        _ => return None,
    })
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_string()))
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Who can reach an address, as far as its name says: `this_machine`,
/// `tailscale`, `local_network` or `internet`.
pub fn scope(url: &str) -> &'static str {
    let host = host_of(url);
    if host.ends_with(".ts.net") {
        return "tailscale";
    }
    if host == "localhost" || host.ends_with(".localhost") {
        return "this_machine";
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) if ip.is_loopback() || ip.is_unspecified() => "this_machine",
        Ok(std::net::IpAddr::V4(v4)) if v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64 => {
            "tailscale"
        }
        Ok(ip) if !blastfurnace_proto::netaddr::public_ip(ip) => "local_network",
        Ok(_) => "internet",
        Err(_) if !host.contains('.') || host.ends_with(".local") || host.ends_with(".lan") => {
            "local_network"
        }
        Err(_) => "internet",
    }
}

impl Server {
    /// Notes how the server stands on its tailnet.
    pub fn set_tailnet(&self, t: Tailnet) {
        if let Ok(mut x) = self.tailnet.lock() {
            *x = t;
        }
    }

    pub fn tailnet(&self) -> Tailnet {
        self.tailnet.lock().map(|t| t.clone()).unwrap_or_default()
    }
}

fn public(srv: &Server) -> String {
    srv.config.public_url.trim_end_matches('/').to_string()
}

/// The address to put in something made for others. Without a choice it is
/// the public one, or the tailnet's while the public one leads nowhere
/// beyond this machine.
pub fn base(srv: &Server, via: Option<&str>) -> Result<String> {
    let t = srv.tailnet();
    match via.unwrap_or("") {
        "" | "auto" => Ok(match t.url {
            Some(u) if scope(&srv.config.public_url) == "this_machine" => u,
            _ => public(srv),
        }),
        "public" => Ok(public(srv)),
        "tailscale" => match t.url {
            Some(u) => Ok(u),
            None => bail!("invalid: this server isn't on a Tailscale network now"),
        },
        _ => bail!("invalid: via is auto, public or tailscale"),
    }
}

/// The address a request came to: the tailnet one if it names that, else
/// the public one. Never another name a request claims.
pub fn base_for(srv: &Server, h: &HeaderMap, uri: &Uri) -> String {
    let asked = uri
        .authority()
        .map(|a| a.as_str())
        .or_else(|| h.get(header::HOST).and_then(|v| v.to_str().ok()))
        .unwrap_or("");
    match srv.tailnet().url {
        Some(u)
            if u.strip_prefix("https://")
                .is_some_and(|x| x.eq_ignore_ascii_case(asked)) =>
        {
            u
        }
        _ => public(srv),
    }
}

/// The ways in, for someone signed in.
fn ways(srv: &Server, admin: bool, outsider: bool) -> Value {
    let public = public(srv);
    let t = srv.tailnet();
    let mut out = vec![];
    if t.url.as_deref() != Some(public.as_str()) {
        out.push(json!({"via": "public", "url": public, "scope": scope(&public)}));
    }
    if outsider {
        return json!({"ways": out, "default": "public"});
    }
    if let Some(u) = &t.url {
        out.push(json!({"via": "tailscale", "url": u, "scope": "tailscale"}));
    }
    let default = match base(srv, None) {
        Ok(b) if t.url.as_deref() == Some(b.as_str()) => "tailscale",
        _ => "public",
    };
    let mut ts = json!({"on": t.url.is_some(), "state": t.state});
    if admin {
        ts["detail"] = json!(t.detail);
        ts["fix"] = json!(fix(&t.state));
    }
    json!({"ways": out, "default": default, "tailscale": ts})
}

/// The addresses this server answers at, and how it stands on Tailscale.
async fn r_reach(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            let (admin, outsider) = srv.with_store(|s| {
                Ok((
                    crate::db::is_admin(s, &a.account)?,
                    crate::community::is_link_guest(s, &a.account)?,
                ))
            })?;
            Ok(ways(&srv, admin, outsider && !admin))
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/reach", get(r_reach))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: &str = "https://forge.tail1234.ts.net:8640";

    #[test]
    fn scopes_say_who_can_reach_an_address() {
        for (u, s) in [
            ("http://127.0.0.1:8640", "this_machine"),
            ("http://[::1]:8640", "this_machine"),
            ("https://localhost:8640", "this_machine"),
            (TS, "tailscale"),
            ("https://100.101.102.103:8640", "tailscale"),
            ("https://192.168.1.5:8640", "local_network"),
            ("https://forge.local", "local_network"),
            ("https://100.20.1.1", "internet"),
            ("https://chat.example.com", "internet"),
            ("https://ts.net.example.com", "internet"),
        ] {
            assert_eq!(scope(u), s, "{u}");
        }
    }

    #[test]
    fn a_request_picks_only_an_address_the_server_has() {
        let dir = tempfile::tempdir().unwrap();
        // Its public URL is http://127.0.0.1.
        let srv = crate::anchor::tests::server(dir.path());
        let host = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, v.parse().unwrap());
            h
        };
        let here = Uri::from_static("/mcp");
        let name = "forge.tail1234.ts.net:8640";
        assert_eq!(base_for(&srv, &host(name), &here), "http://127.0.0.1");
        assert!(base(&srv, Some("tailscale")).is_err());
        srv.set_tailnet(Tailnet {
            url: Some(TS.into()),
            state: "on".into(),
            detail: String::new(),
        });
        assert_eq!(base_for(&srv, &host(name), &here), TS);
        assert_eq!(
            base_for(&srv, &host("evil.ts.net:8640"), &here),
            "http://127.0.0.1"
        );
        // HTTP/2 names the host in the request's address.
        let h2: Uri = format!("{TS}/mcp").parse().unwrap();
        assert_eq!(base_for(&srv, &HeaderMap::new(), &h2), TS);
        // The public address leads nowhere, so the tailnet is the default.
        assert_eq!(base(&srv, None).unwrap(), TS);
        assert_eq!(base(&srv, Some("public")).unwrap(), "http://127.0.0.1");
        assert!(base(&srv, Some("carrier pigeon")).is_err());
        // Only admins read why, and join-link accounts don't see the tailnet.
        assert!(ways(&srv, false, false)["tailscale"]["detail"].is_null());
        assert!(!ways(&srv, false, true).to_string().contains("ts.net"));
    }
}
