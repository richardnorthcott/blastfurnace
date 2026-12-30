// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! One Blastfurnace server's admin API, reached with an admin key.

use serde_json::{json, Value};
use std::time::Duration;
use url::Url;

/// What an admin key starts with. A person's session or an integration
/// token is refused: this app should hold nothing that can write posts.
pub const KEY_PREFIX: &str = "bfadm_";
/// Features, as a server lists them.
pub const UPKEEP: &str = "admin.upkeep";
pub const HOSTING: &str = "hosting";
pub const AREAS: &str = "access.areas";
/// From version 2 with an AI of its own.
pub const TRANSLATE: &str = "translate";
pub const REPEATS: &str = "scheduled.repeat";
/// From version 2 through several providers.
pub const SMS: &str = "sms.send";
pub const TEST_TOKEN_PREFIX: &str = "bfit_";
const TIMEOUT: Duration = Duration::from_secs(20);
/// A server answers for a team once it has started or stopped.
const TEAM_TIMEOUT: Duration = Duration::from_secs(120);
/// No answer of these routes comes near this; a server that sends more is
/// broken or isn't Blastfurnace.
const MAX_BODY: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Fault {
    /// No answer: the network, the address or the certificate.
    Unreachable(String),
    /// The key is wrong, ended or was revoked.
    Refused(String),
    /// The key works, but may not do this.
    Forbidden(String),
    /// The server answered with another error.
    Answered(u16, String),
    /// It wants a yes first; its whole answer, whose `code` says about what
    /// (`confirm_needed`, `in_other_spaces`).
    Confirm(Value),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::Unreachable(m) => write!(f, "The server can't be reached: {m}"),
            Fault::Refused(m) => write!(f, "The server refused the key: {m}"),
            Fault::Forbidden(m) => {
                write!(f, "The server doesn't allow that with an admin key: {m}")
            }
            // What was asked for can't be, in the server's own words.
            Fault::Answered(400 | 409, m) => {
                write!(f, "{}", m.strip_prefix("invalid: ").unwrap_or(m))
            }
            Fault::Answered(c, m) => write!(f, "The server answered with an error ({c}): {m}"),
            Fault::Confirm(c) => write!(
                f,
                "The server wants a confirmation first: {}",
                c["error"].as_str().unwrap_or("it gave no reason")
            ),
        }
    }
}
impl std::error::Error for Fault {}

/// The origin of a typed address. `https` is assumed; plain `http` is only
/// for this machine, since the key would travel in the clear.
pub fn parse_address(typed: &str) -> Result<Url, String> {
    let t = typed.trim();
    if t.is_empty() {
        return Err("Type the server's address.".into());
    }
    let full = if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    };
    let mut u = Url::parse(&full).map_err(|_| "That isn't a web address.".to_string())?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err("Leave the name and password out of the address.".into());
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err("That isn't a web address.".into());
    }
    match u.scheme() {
        "https" => {}
        "http" if is_loopback(&u) => {}
        "http" => {
            return Err(
                "Use https://. Plain http:// would show the admin key to the network; it is only allowed for a server on this computer.".into(),
            )
        }
        _ => return Err("The address starts with https://".into()),
    }
    u.set_path("/");
    u.set_query(None);
    u.set_fragment(None);
    Ok(u)
}

pub fn is_loopback(u: &Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

/// The deepest cause of an error, which is the part that says why.
fn why(e: &dyn std::error::Error) -> String {
    let mut last = e;
    while let Some(next) = last.source() {
        last = next;
    }
    plain(&last.to_string())
}

/// The usual certificate troubles, in words that say what to do.
pub(crate) fn plain(e: &str) -> String {
    let m = if e.contains("UnknownIssuer") {
        "this computer doesn't trust the server's certificate. Use one from a known authority, or add your own authority to this computer's trusted certificates"
    } else if e.contains("NotValidForName") {
        "the server's certificate is for another address"
    } else if e.contains("certificate: Expired") || e.contains("certificate: certificate expired") {
        "the server's certificate has ended"
    } else {
        return e.into();
    };
    m.into()
}

/// An id as one part of a path. Ids come from the server, and one with a
/// slash would reach another route.
fn id_part(id: &str) -> Result<&str, Fault> {
    let fine = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if id.is_empty() || !id.chars().all(fine) {
        return Err(Fault::Answered(200, "it gave an id that isn't one".into()));
    }
    Ok(id)
}

/// What an admin key may do to a hosted team. Removing one isn't here: it
/// takes a person with a fresh password.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TeamAct {
    Backup,
    Pause,
    Resume,
    Restart,
    SetupLink,
}

#[derive(Clone)]
pub struct Api {
    pub base: Url,
    http: reqwest::Client,
    key: Option<String>,
}

impl Api {
    pub fn new(base: Url, key: Option<String>) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            // A redirect could carry the key somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("Pyrometer/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { base, http, key })
    }

    /// The same server, asked with another token or none.
    pub fn with_key(&self, key: Option<String>) -> Self {
        Self {
            key,
            ..self.clone()
        }
    }

    pub async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Fault> {
        let url = self
            .base
            .join(path)
            .map_err(|e| Fault::Unreachable(e.to_string()))?;
        let slow = method != reqwest::Method::GET && path.starts_with("/v1/admin/teams");
        let mut rq = self.http.request(method, url);
        if slow {
            rq = rq.timeout(TEAM_TIMEOUT);
        }
        if let Some(k) = &self.key {
            rq = rq.bearer_auth(k);
        }
        if let Some(b) = &body {
            rq = rq.json(b);
        }
        let mut r = rq.send().await.map_err(|e| {
            Fault::Unreachable(if e.is_timeout() {
                "it took too long to answer".into()
            } else {
                why(&e)
            })
        })?;
        let status = r.status();
        let mut bytes = vec![];
        while let Some(c) = r.chunk().await.map_err(|e| Fault::Unreachable(why(&e)))? {
            if bytes.len() + c.len() > MAX_BODY {
                return Err(Fault::Answered(
                    status.as_u16(),
                    "the answer is too long".into(),
                ));
            }
            bytes.extend_from_slice(&c);
        }
        let v: Option<Value> = serde_json::from_slice(&bytes).ok();
        if status.is_success() {
            return match v {
                Some(v) => Ok(v),
                None if bytes.is_empty() => Ok(Value::Null),
                None => Err(Fault::Answered(
                    status.as_u16(),
                    "that isn't a Blastfurnace server's answer".into(),
                )),
            };
        }
        if let Some(v) = v
            .as_ref()
            .filter(|v| v["code"] == "confirm_needed" || v["code"] == "in_other_spaces")
        {
            return Err(Fault::Confirm(v.clone()));
        }
        let m = v
            .as_ref()
            .and_then(|v| v["error"].as_str())
            .unwrap_or(status.canonical_reason().unwrap_or("no reason given"))
            .chars()
            .take(300)
            .collect::<String>();
        Err(match status.as_u16() {
            401 => Fault::Refused(m),
            403 => Fault::Forbidden(m.trim_start_matches("forbidden: ").into()),
            c => Fault::Answered(c, m),
        })
    }

    pub async fn get(&self, path: &str) -> Result<Value, Fault> {
        self.call(reqwest::Method::GET, path, None).await
    }

    pub async fn well_known(&self) -> Result<Value, Fault> {
        let v = self.with_key(None).get("/.well-known/blastfurnace").await?;
        if !v["features"].is_object() {
            return Err(Fault::Answered(
                200,
                "there is a web server here, but it isn't Blastfurnace".into(),
            ));
        }
        Ok(v)
    }

    pub async fn dashboard(&self, history: bool) -> Result<Value, Fault> {
        self.get(&format!("/v1/admin/dashboard?history={history}"))
            .await
            // Every working key may read this one.
            .map_err(|f| match f {
                Fault::Forbidden(m) => Fault::Refused(m),
                f => f,
            })
    }
    pub async fn health(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/health").await
    }
    pub async fn keys(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/keys").await
    }
    pub async fn logs(&self, level: &str, limit: u32) -> Result<Value, Fault> {
        let level = match level {
            "error" | "warn" | "info" => level,
            _ => "info",
        };
        self.get(&format!(
            "/v1/admin/logs?level={level}&limit={}",
            limit.min(500)
        ))
        .await
    }
    pub async fn settings(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/settings").await
    }
    /// Version, restart and updates (`admin.upkeep`).
    pub async fn upkeep(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/upkeep").await
    }
    /// Has the server ask GitHub for the latest release now.
    pub async fn check_update(&self) -> Result<Value, Fault> {
        self.call(reqwest::Method::POST, "/v1/admin/update/check", None)
            .await
    }
    /// Puts one setting back to its default. `Fault::Confirm` when that
    /// might cut this admin off, until `confirm`.
    pub async fn restore_setting(&self, key: &str, confirm: bool) -> Result<Value, Fault> {
        self.call(
            reqwest::Method::POST,
            "/v1/admin/settings/restore",
            Some(json!({"keys": [key], "confirm": confirm})),
        )
        .await
    }
    async fn post(&self, path: &str, body: Option<Value>) -> Result<Value, Fault> {
        self.call(reqwest::Method::POST, path, body).await
    }

    /// The teams this server hosts (`hosting`), itself first.
    pub async fn teams(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/teams").await
    }
    /// Answers `{team, setup_link, app_link}`; the setup link is a secret
    /// that makes the team's first admin.
    pub async fn new_team(&self, name: &str, address: Option<&str>) -> Result<Value, Fault> {
        let mut b = json!({ "name": name });
        if let Some(a) = address {
            b["address"] = json!(a);
        }
        self.post("/v1/admin/teams", Some(b)).await
    }
    pub async fn team_do(&self, team: &str, act: TeamAct) -> Result<Value, Fault> {
        let act = match act {
            TeamAct::Backup => "backup",
            TeamAct::Pause => "pause",
            TeamAct::Resume => "resume",
            TeamAct::Restart => "restart",
            TeamAct::SetupLink => "setup-link",
        };
        self.post(&format!("/v1/admin/teams/{}/{act}", id_part(team)?), None)
            .await
    }

    /// Whether the server names this team to people choosing where to sign in.
    pub async fn list_team(&self, team: &str, listed: bool) -> Result<Value, Fault> {
        self.call(
            reqwest::Method::PUT,
            &format!("/v1/admin/teams/{}", id_part(team)?),
            Some(json!({ "listed": listed })),
        )
        .await
    }

    /// The areas a member can be limited to, and ready-made choices
    /// (`access.areas`).
    pub async fn access(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/access").await
    }
    pub async fn members(&self, q: &str, after: Option<&str>) -> Result<Value, Fault> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("limit", "50")
            .append_pair("q", q)
            .extend_pairs(after.map(|a| ("after", a)))
            .finish();
        self.get(&format!("/v1/admin/members?{query}")).await
    }
    /// Limits a member to `areas`. `Fault::Confirm` with the workspaces
    /// they are still in, until `leave` takes them out of those. Giving
    /// access back is a person's to do (`Fault::Forbidden`).
    pub async fn set_access(
        &self,
        member: &str,
        areas: &[String],
        leave: bool,
    ) -> Result<Value, Fault> {
        let mut b = json!({ "areas": areas });
        if leave {
            b["leave"] = json!(true);
        }
        self.call(
            reqwest::Method::PUT,
            &format!("/v1/admin/members/{}/access", id_part(member)?),
            Some(b),
        )
        .await
    }
    /// A one-time invite; whoever uses it starts limited to `areas`.
    pub async fn invite(&self, areas: Option<&[String]>) -> Result<Value, Fault> {
        self.post("/v1/admin/invites", areas.map(|a| json!({ "areas": a })))
            .await
    }

    /// The AI that translates (`translate` 2). Its key is never in here,
    /// only whether there is one.
    pub async fn translate_ai(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/translate-ai").await
    }
    /// Takes `{provider, model, endpoint, key?}`. Without `key` the one the
    /// server has stays, unless the provider or endpoint changes.
    pub async fn set_translate_ai(&self, ai: &Value) -> Result<Value, Fault> {
        self.call(
            reqwest::Method::PUT,
            "/v1/admin/translate-ai",
            Some(ai.clone()),
        )
        .await
    }
    pub async fn ai_providers(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/ai/providers").await
    }

    /// Pauses everything that repeats of one person (`scheduled.repeat`).
    pub async fn pause_repeats(&self, member: &str) -> Result<Value, Fault> {
        self.post(
            &format!("/v1/admin/scheduled/{}/pause", id_part(member)?),
            None,
        )
        .await
    }

    /// The messaging channels, with which secrets each has but not the secrets.
    pub async fn channels(&self) -> Result<Value, Fault> {
        self.get("/v1/admin/channels").await
    }
    /// Changes what `values` names. The server checks the account with the
    /// provider before it saves.
    pub async fn set_channel(&self, kind: &str, values: &Value) -> Result<Value, Fault> {
        self.call(
            reqwest::Method::PUT,
            &format!("/v1/admin/channels/{}", id_part(kind)?),
            Some(values.clone()),
        )
        .await
    }

    pub async fn set_setting(&self, key: &str, value: Value) -> Result<Value, Fault> {
        let mut values = serde_json::Map::new();
        values.insert(key.into(), value);
        self.call(
            reqwest::Method::PUT,
            "/v1/admin/settings",
            Some(json!({ "values": values })),
        )
        .await
    }
}
