// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The tests an admin can run against a live server.
//!
//! All but the message test only read. That one is off until the admin
//! gives a token for it, and writes a reply in one thread it keeps using.

use crate::api::{is_loopback, Api, Fault};
use crate::now_ms;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAY: i64 = 86_400_000;
const STEP: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Pass,
    Warn,
    Fail,
    /// Didn't run: it doesn't apply here, or something before it failed.
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: String,
    pub group: &'static str,
    pub label: String,
    pub outcome: Outcome,
    pub value: String,
    /// What it means or what to do, when that isn't plain.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

fn check(
    id: &str,
    group: &'static str,
    label: &str,
    outcome: Outcome,
    value: impl Into<String>,
) -> Check {
    Check {
        id: id.into(),
        group,
        label: label.into(),
        outcome,
        value: value.into(),
        detail: String::new(),
    }
}
impl Check {
    fn why(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }
}

pub const CONNECTION: &str = "Connection";
pub const ACCESS: &str = "Access";
pub const HEALTH: &str = "Health";
pub const SPEED: &str = "Speed";
pub const MESSAGES: &str = "Messages";

/// The message test's token, and the thread it wrote in before.
#[derive(Default, Clone)]
pub struct MessageTest {
    pub token: Option<String>,
    pub post: Option<String>,
}

pub struct Report {
    pub checks: Vec<Check>,
    /// The thread the message test used.
    pub post: Option<String>,
}

pub fn report_json(at: i64, took_ms: u64, checks: &[Check]) -> Value {
    json!({"at": at, "took_ms": took_ms, "checks": checks})
}

/// Runs every test in order, telling `each` as they finish.
pub async fn run(api: &Api, msg: MessageTest, each: impl Fn(&Check) + Send + Sync) -> Report {
    let mut r = Report {
        checks: vec![],
        post: msg.post.clone(),
    };
    let mut add = |c: Check| {
        each(&c);
        r.checks.push(c);
    };

    let reached = network(api, &mut add).await;
    let hello = if reached {
        Some(api.well_known().await)
    } else {
        None
    };
    match &hello {
        Some(Ok(v)) => add(check(
            "answers",
            CONNECTION,
            "Blastfurnace answers",
            Outcome::Pass,
            format!("version {}", software(v).unwrap_or("not given")),
        )),
        Some(Err(e)) => add(check(
            "answers",
            CONNECTION,
            "Blastfurnace answers",
            Outcome::Fail,
            "no",
        )
        .why(e.to_string())),
        None => add(check(
            "answers",
            CONNECTION,
            "Blastfurnace answers",
            Outcome::Skip,
            "not reached",
        )),
    }
    if !matches!(hello, Some(Ok(_))) {
        for (g, l) in [
            (ACCESS, "Access"),
            (HEALTH, "Health"),
            (SPEED, "Speed"),
            (MESSAGES, "Messages"),
        ] {
            add(check(
                &format!("{g}-skipped"),
                g,
                l,
                Outcome::Skip,
                "the server didn't answer",
            ));
        }
        return r;
    }

    let dash = access(api, &mut add).await;
    health(api, dash.as_ref(), &mut add).await;
    speed(api, dash.is_some(), &mut add).await;
    let post = messages(api, msg, &mut add).await;
    if post.is_some() {
        r.post = post;
    }
    r
}

/// The version in the well-known document (`blastfurnace-server/1.0.3`).
pub fn software(hello: &Value) -> Option<&str> {
    hello["software"]
        .as_str()
        .map(|s| s.rsplit('/').next().unwrap_or(s))
}

/// The address, the encryption and the certificate, below HTTP.
async fn network(api: &Api, add: &mut impl FnMut(Check)) -> bool {
    let host = api
        .base
        .host_str()
        .unwrap_or("")
        .trim_matches(['[', ']'])
        .to_string();
    let port = api.base.port_or_known_default().unwrap_or(443);
    let t = Instant::now();
    let addrs: Vec<_> =
        match tokio::time::timeout(STEP, tokio::net::lookup_host((host.as_str(), port))).await {
            Ok(Ok(a)) => a.collect(),
            Ok(Err(e)) => {
                add(check(
                    "address",
                    CONNECTION,
                    "The address is found",
                    Outcome::Fail,
                    "not found",
                )
                .why(format!(
                "{host}: {e}. Check the spelling, and that you are on the same network or tailnet."
            )));
                return false;
            }
            Err(_) => {
                add(check(
                    "address",
                    CONNECTION,
                    "The address is found",
                    Outcome::Fail,
                    "no answer",
                )
                .why("Name lookup took over 10 seconds."));
                return false;
            }
        };
    add(check(
        "address",
        CONNECTION,
        "The address is found",
        Outcome::Pass,
        format!(
            "{} in {} ms",
            addrs
                .first()
                .map(|a| a.ip().to_string())
                .unwrap_or_default(),
            t.elapsed().as_millis()
        ),
    ));

    let t = Instant::now();
    let tcp = match tokio::time::timeout(STEP, tokio::net::TcpStream::connect(&addrs[..])).await {
        Ok(Ok(s)) => s,
        other => {
            let why = match other {
                Ok(Err(e)) => e.to_string(),
                _ => "no answer in 10 seconds".into(),
            };
            add(check(
                "connect",
                CONNECTION,
                "The server takes connections",
                Outcome::Fail,
                "no",
            )
            .why(format!(
                "Port {port}: {why}. The server may be stopped, or a firewall is in the way."
            )));
            return false;
        }
    };
    add(check(
        "connect",
        CONNECTION,
        "The server takes connections",
        Outcome::Pass,
        format!("{} ms", t.elapsed().as_millis()),
    ));

    if api.base.scheme() == "http" {
        let here = if is_loopback(&api.base) {
            "not needed on this computer"
        } else {
            "none"
        };
        add(check(
            "encryption",
            CONNECTION,
            "Encryption",
            Outcome::Skip,
            here,
        ));
        add(check(
            "certificate",
            CONNECTION,
            "Certificate",
            Outcome::Skip,
            here,
        ));
        return true;
    }
    match handshake(&host, tcp).await {
        Ok(h) => {
            add(match (h.tls13, h.post_quantum) {
                (true, true) => check("encryption", CONNECTION, "Encryption", Outcome::Pass, format!("TLS 1.3, post-quantum ({})", h.group)),
                (true, false) => check("encryption", CONNECTION, "Encryption", Outcome::Warn, format!("TLS 1.3 ({})", h.group))
                    .why("The key exchange isn't post-quantum. Blastfurnace offers that itself, so a proxy in front of it is probably answering."),
                (false, _) => check("encryption", CONNECTION, "Encryption", Outcome::Warn, "older than TLS 1.3")
                    .why("Blastfurnace speaks TLS 1.3 only, so a proxy in front of it is answering. Turn on TLS 1.3 there."),
            });
            add(certificate(h.not_after, now_ms()));
            true
        }
        Err(e) => {
            add(check(
                "encryption",
                CONNECTION,
                "Encryption",
                Outcome::Fail,
                "no secure connection",
            )
            .why(e));
            false
        }
    }
}

fn certificate(not_after: Option<i64>, now: i64) -> Check {
    let c = |o, v: String| check("certificate", CONNECTION, "Certificate", o, v);
    let Some(end) = not_after else {
        return c(Outcome::Warn, "its end date can't be read".into());
    };
    let days = (end - now) / DAY;
    let v = format!("trusted, {days} days left");
    match days {
        ..=6 => c(Outcome::Fail, v).why("Renew it now: people can't connect once it ends."),
        7..=20 => c(Outcome::Warn, v)
            .why("Automatic renewal usually happens before this. Check that it works."),
        _ => c(Outcome::Pass, v),
    }
}

struct Shake {
    tls13: bool,
    post_quantum: bool,
    group: String,
    not_after: Option<i64>,
}

async fn handshake(host: &str, tcp: tokio::net::TcpStream) -> Result<Shake, String> {
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .and_then(|b| b.with_platform_verifier())
    .map_err(|e| e.to_string())?
    .with_no_client_auth();
    let name =
        rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    let s = tokio::time::timeout(
        STEP,
        tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp),
    )
    .await
    .map_err(|_| "The secure connection took over 10 seconds.".to_string())?
    .map_err(|e| crate::api::plain(&e.to_string()))?;
    let c = s.get_ref().1;
    let group = c
        .negotiated_key_exchange_group()
        .map(|g| format!("{:?}", g.name()))
        .unwrap_or_else(|| "key exchange not known".into());
    let not_after = c.peer_certificates().and_then(|l| l.first()).and_then(|d| {
        let (_, x) = x509_parser::parse_x509_certificate(d.as_ref()).ok()?;
        Some(x.validity().not_after.timestamp() * 1000)
    });
    Ok(Shake {
        tls13: c.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_3),
        post_quantum: group.contains("MLKEM"),
        group,
        not_after,
    })
}

async fn access(api: &Api, add: &mut impl FnMut(Check)) -> Option<Value> {
    let dash = match api.dashboard(false).await {
        Ok(d) => {
            add(check(
                "key",
                ACCESS,
                "The admin key works",
                Outcome::Pass,
                "accepted",
            ));
            Some(d)
        }
        Err(e) => {
            add(
                check("key", ACCESS, "The admin key works", Outcome::Fail, "no").why(e.to_string()),
            );
            None
        }
    };
    // The same question with no key: a server or proxy that answers it
    // shows its state to anyone.
    add(match api.with_key(None).dashboard(false).await {
        Err(Fault::Refused(_) | Fault::Forbidden(_)) => check(
            "strangers",
            ACCESS,
            "Strangers are kept out",
            Outcome::Pass,
            "refused without a key",
        ),
        Err(e) => check(
            "strangers",
            ACCESS,
            "Strangers are kept out",
            Outcome::Warn,
            "not certain",
        )
        .why(e.to_string()),
        Ok(_) => check(
            "strangers",
            ACCESS,
            "Strangers are kept out",
            Outcome::Fail,
            "anyone can read the admin dashboard",
        )
        .why("The server answered without a key. A proxy in front of it may be adding one."),
    });
    if let Some(at) = dash.as_ref().and_then(|d| d["at"].as_i64()) {
        let off = (now_ms() - at) / 1000;
        add(if off.abs() <= 30 {
            check(
                "clock",
                ACCESS,
                "Clocks agree",
                Outcome::Pass,
                format!("{} s apart", off.abs()),
            )
        } else {
            check("clock", ACCESS, "Clocks agree", Outcome::Warn, format!("{} s apart", off.abs()))
                .why("Signed requests are refused when clocks are over 5 minutes apart. Turn on automatic time on both machines.")
        });
    }
    dash
}

async fn health(api: &Api, dash: Option<&Value>, add: &mut impl FnMut(Check)) {
    let h = match api.health().await {
        Ok(h) => h,
        Err(e) => {
            add(check(
                "health",
                HEALTH,
                "The server's own checks",
                Outcome::Skip,
                "not allowed to ask",
            )
            .why(e.to_string()));
            return;
        }
    };
    let items = h["checks"].as_array().cloned().unwrap_or_default();
    let mut fine = 0;
    let mut said = vec![];
    for c in &items {
        let outcome = match c["status"].as_str() {
            Some("warning") => Outcome::Warn,
            Some("error") => Outcome::Fail,
            _ => {
                fine += 1;
                continue;
            }
        };
        said.push(c["id"].as_str().unwrap_or("").to_string());
        let value = match &c["value"] {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        add(check(
            &format!("health-{}", c["id"].as_str().unwrap_or("")),
            HEALTH,
            c["label"].as_str().unwrap_or("Unnamed check"),
            outcome,
            value,
        )
        .why(c["detail"].as_str().unwrap_or("")));
    }
    add(check(
        "health",
        HEALTH,
        "The server's own checks",
        Outcome::Pass,
        format!("{fine} of {} are fine", items.len()),
    ));
    let Some(d) = dash else { return };
    for a in d["alerts"].as_array().into_iter().flatten() {
        let outcome = match a["level"].as_str() {
            Some("critical") => Outcome::Fail,
            Some("warn") => Outcome::Warn,
            _ => continue,
        };
        let code = a["code"].as_str().unwrap_or("alert");
        // The health list has already said it, in more words.
        if said.iter().any(|id| same_trouble(id, code)) {
            continue;
        }
        add(
            check(&format!("alert-{code}"), HEALTH, &title(code), outcome, "")
                .why(a["message"].as_str().unwrap_or("")),
        );
    }
    let b = &d["storage"]["backup"];
    if b.is_object() && b["made_at"].is_null() {
        add(check("backup", HEALTH, "Backups", Outcome::Warn, "none made")
            .why("The server knows of no backup made with blastfurnace-server backup. Ignore this if something else backs it up."));
    }
}

/// Whether a health check and a dashboard alert are about the same thing.
fn same_trouble(health: &str, alert: &str) -> bool {
    matches!(
        (health, alert),
        ("disk", "disk_low")
            | ("audit", "audit_broken")
            | ("errors", "log_problems")
            | ("tailscale", "tailscale_down")
            | ("runs", "runs_failed")
    ) || (health.starts_with("cert") && alert.starts_with("certificate_"))
}

/// `disk_low` as words.
fn title(code: &str) -> String {
    let w = code.replace('_', " ");
    let mut c = w.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

fn percentile(sorted: &[u128], p: usize) -> u128 {
    sorted[((sorted.len() * p).div_ceil(100)).clamp(1, sorted.len()) - 1]
}

async fn speed(api: &Api, keyed: bool, add: &mut impl FnMut(Check)) {
    let mut times = vec![];
    for _ in 0..20 {
        let t = Instant::now();
        if let Err(e) = api.well_known().await {
            add(check(
                "latency",
                SPEED,
                "Answer time",
                Outcome::Fail,
                "an answer was lost",
            )
            .why(e.to_string()));
            return;
        }
        times.push(t.elapsed().as_millis());
    }
    times.sort_unstable();
    let (mid, slow) = (percentile(&times, 50), percentile(&times, 95));
    let c = check(
        "latency",
        SPEED,
        "Answer time",
        if slow > 1000 {
            Outcome::Warn
        } else {
            Outcome::Pass
        },
        format!("{mid} ms usual, {slow} ms slowest of 20"),
    );
    add(if slow > 1000 {
        c.why("Over a second feels slow in the apps. The network between here and the server counts too.")
    } else {
        c
    });

    // Ten at once: enough to show a server that answers one at a time,
    // far too few to trouble it.
    let t = Instant::now();
    let all = futures_util::future::join_all((0..10).map(|_| api.well_known())).await;
    let lost = all.iter().filter(|r| r.is_err()).count();
    add(if lost == 0 {
        check(
            "together",
            SPEED,
            "Ten questions at once",
            Outcome::Pass,
            format!("all answered in {} ms", t.elapsed().as_millis()),
        )
    } else {
        check(
            "together",
            SPEED,
            "Ten questions at once",
            Outcome::Fail,
            format!("{lost} lost"),
        )
    });

    if !keyed {
        return;
    }
    let t = Instant::now();
    if api.dashboard(true).await.is_ok() {
        let ms = t.elapsed().as_millis();
        let slow = ms > 2000;
        let c = check(
            "database",
            SPEED,
            "Database reads",
            if slow { Outcome::Warn } else { Outcome::Pass },
            format!("a week of history in {ms} ms"),
        );
        add(if slow {
            c.why("The disk may be slow or busy.")
        } else {
            c
        });
    }
}

async fn messages(api: &Api, msg: MessageTest, add: &mut impl FnMut(Check)) -> Option<String> {
    const LABEL: &str = "Write a message and read it back";
    let Some(token) = msg.token else {
        add(
            check("message", MESSAGES, LABEL, Outcome::Skip, "not set up")
                .why("Give this server a test token to turn it on."),
        );
        return None;
    };
    let api = api.with_key(Some(token));
    match round_trip(&api, msg.post).await {
        Ok((post, ms)) => {
            add(check(
                "message",
                MESSAGES,
                LABEL,
                Outcome::Pass,
                format!("{ms} ms there and back"),
            ));
            Some(post)
        }
        Err(e) => {
            add(check("message", MESSAGES, LABEL, Outcome::Fail, "failed").why(e));
            None
        }
    }
}

async fn round_trip(api: &Api, known: Option<String>) -> Result<(String, u128), String> {
    let mark = format!("Pyrometer test {}", now_ms());
    let body = json!({"body": format!("{mark}. This only checks that messages arrive.")});
    let t = Instant::now();
    let reply = |post: String| {
        let (api, body) = (api, body.clone());
        async move {
            api.call(
                reqwest::Method::POST,
                &format!("/v1/posts/{post}/comments"),
                Some(body),
            )
            .await
            .map(|_| post)
        }
    };
    let known = known.filter(|p| p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    let post = match known {
        Some(p) => match reply(p).await {
            Ok(p) => Some(p),
            Err(Fault::Answered(404, _)) => None, // someone deleted the thread
            Err(e) => return Err(e.to_string()),
        },
        None => None,
    };
    let post = match post {
        Some(p) => p,
        None => {
            let me = api
                .get("/v1/integration")
                .await
                .map_err(|e| e.to_string())?;
            let space = me["spaces"][0]["id"]
                .as_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                .ok_or("The test token has no workspace to write in.")?;
            let made = api
                .call(
                    reqwest::Method::POST,
                    &format!("/v1/spaces/{space}/posts"),
                    Some(json!({"title": "Pyrometer message test", "body": "Pyrometer replies here when an admin runs the message test. Delete this thread any time.", "type": "discussion"})),
                )
                .await
                .map_err(|e| e.to_string())?;
            let p = made["post"]
                .as_str()
                .ok_or("The server didn't say where the post went.")?
                .to_string();
            reply(p).await.map_err(|e| e.to_string())?
        }
    };
    let tree = api
        .get(&format!("/v1/posts/{post}"))
        .await
        .map_err(|e| e.to_string())?;
    if !tree.to_string().contains(&mark) {
        return Err("The message was accepted but isn't in the thread.".into());
    }
    Ok((post, t.elapsed().as_millis()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_are_judged_by_days_left() {
        let at = |d: i64| certificate(Some(d * DAY + 1), 0).outcome;
        assert_eq!(at(-1), Outcome::Fail);
        assert_eq!(at(6), Outcome::Fail);
        assert_eq!(at(7), Outcome::Warn);
        assert_eq!(at(21), Outcome::Pass);
        assert_eq!(certificate(None, 0).outcome, Outcome::Warn);
    }

    #[test]
    fn percentiles() {
        let v: Vec<u128> = (1..=20).collect();
        assert_eq!((percentile(&v, 50), percentile(&v, 95)), (10, 19));
        assert_eq!(percentile(&[7], 95), 7);
    }

    #[test]
    fn codes_read_as_words() {
        assert_eq!(title("disk_low"), "Disk low");
    }
}
