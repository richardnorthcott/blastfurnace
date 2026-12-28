// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! SMS in Japan through NTT CPaaS (docs.nttcpaas.com/api/sms.html), for
//! urgent alerts only.
//!
//! This channel is deliberately narrow: it is off until an admin turns it
//! on, it carries only urgent alerts (an SLA breach on a ticket you own,
//! or an app's send marked urgent), only to people who linked their number
//! (texting the link code is the opt-in; `stop` undoes it), only to
//! Japanese numbers, and it stops for the month when the yen cap is
//! reached. Everything else stays on the other channels.
//!
//! The admin gives the tenant's API host (`{baseURL}.ibapi.nttcpaas.com`,
//! from the portal's developer tab), the API key (or
//! `keychain:<service>`, read from the macOS Keychain when sending) and
//! the sender number. Messages go out with `POST /sms/3/messages`,
//! `Authorization: App <key>`, body `{messages: [{sender, destinations:
//! [{to, messageId}], content: {text}, webhooks: {delivery: {url}}}]}`;
//! numbers are international without the `+` (`8190…`).
//!
//! NTT CPaaS calls back with JSON `{results: [...]}`: delivery reports
//! (`messageId`, `status.groupName`: PENDING, DELIVERED, UNDELIVERABLE,
//! EXPIRED, REJECTED; `error.name`) and inbound texts (`messageId`,
//! `from`, `to`, `text`, `receivedAt`) when the number takes them. It can
//! sign callbacks with HTTP Basic: the server makes `webhook_password`,
//! and the admin enters user `blastfurnace` and that password in the
//! portal's authentication settings. Callbacks without it are refused.
//!
//! The wire format is in plain functions ([`send_body`], [`map`],
//! [`parts`]) with no server state, so it can be lifted out on its own.

use super::*;
use base64::Engine as _;

/// The user name NTT CPaaS sends with its callbacks (HTTP Basic).
pub const HOOK_USER: &str = "blastfurnace";
/// What a message costs when the admin doesn't say, in yen.
pub const DEFAULT_YEN_PER_PART: i64 = 10;
/// The monthly cap when the admin doesn't say, in yen.
pub const DEFAULT_MONTHLY_CAP_YEN: i64 = 3000;
/// The longest text, in characters (ten UCS-2 parts).
pub const MAX_LEN: usize = 670;

pub struct Ntt(pub Conf);

/// The API address for a tenant host such as `abc123.ibapi.nttcpaas.com`.
pub fn base_for(host: &str) -> String {
    format!("https://{}", host.trim().trim_end_matches('/'))
}

/// Whether `host` is an NTT CPaaS API host.
pub fn good_host(host: &str) -> bool {
    let Some(sub) = host.strip_suffix(".ibapi.nttcpaas.com") else {
        return false;
    };
    !sub.is_empty()
        && sub.len() <= 63
        && sub.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A Japanese mobile number in E.164 (`+81` and 9 or 10 digits).
pub fn japanese(e164: &str) -> bool {
    e164.strip_prefix("+81")
        .is_some_and(|d| (9..=10).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

/// How many SMS parts a text takes: 160 / 153 characters for plain
/// ASCII, 70 / 67 otherwise (Japanese goes as UCS-2).
pub fn parts(text: &str) -> i64 {
    let n = text.chars().count() as i64;
    let ascii = text.chars().all(|c| c == '\n' || (' '..='~').contains(&c));
    let (one, each) = if ascii { (160, 153) } else { (70, 67) };
    if n <= one {
        1
    } else {
        (n + each - 1) / each
    }
}

/// The body of `POST /sms/3/messages` for one text to one number.
pub fn send_body(sender: &str, to_e164: &str, id: &str, text: &str, report_url: &str) -> Value {
    let mut m = json!({
        "sender": sender,
        "destinations": [{"to": to_e164.trim_start_matches('+'), "messageId": id}],
        "content": {"text": text},
    });
    if report_url.starts_with("https://") {
        m["webhooks"] = json!({"delivery": {"url": report_url}, "contentType": "application/json"});
    }
    json!({"messages": [m]})
}

/// The message id and whether NTT CPaaS took it, from a send's answer.
pub fn sent(v: &Value) -> Result<String> {
    let m = &v["messages"][0];
    let group = m["status"]["groupName"].as_str().unwrap_or("");
    ensure!(
        group != "REJECTED" && group != "UNDELIVERABLE",
        "NTT CPaaS refused the message: {}",
        m["status"]["description"]
            .as_str()
            .or(m["status"]["name"].as_str())
            .unwrap_or(group)
    );
    Ok(m["messageId"].as_str().unwrap_or("").to_string())
}

/// Inbound texts and delivery reports from a callback's JSON.
pub fn map(v: &Value) -> (Vec<InMsg>, Vec<StatusUpdate>) {
    let (mut msgs, mut sts) = (vec![], vec![]);
    for r in v["results"].as_array().into_iter().flatten() {
        let id = sid(&r["messageId"]);
        if let Some(group) = r["status"]["groupName"].as_str() {
            let status = match group {
                "DELIVERED" => "delivered",
                "UNDELIVERABLE" | "EXPIRED" | "REJECTED" => "failed",
                _ => continue,
            };
            let reason = (status == "failed").then(|| {
                format!(
                    "NTT CPaaS: {}",
                    r["error"]["name"]
                        .as_str()
                        .filter(|n| *n != "NO_ERROR")
                        .unwrap_or(group)
                )
            });
            sts.push(StatusUpdate {
                platform_id: id,
                status,
                reason,
            });
        } else if let (Some(from), Some(text)) = (r["from"].as_str(), r["text"].as_str()) {
            let from = format!("+{}", from.trim_start_matches('+'));
            msgs.push(InMsg {
                user: from.clone(),
                address: from,
                name: String::new(),
                text: text.to_string(),
                reply_to: None,
                button: None,
                id,
                reply_token: None,
            });
        }
    }
    (msgs, sts)
}

/// The `Authorization` value NTT CPaaS sends when Basic auth is set.
pub fn hook_auth(password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{HOOK_USER}:{password}"))
    )
}

/// A month in Japan time (UTC+9), such as `2026-12`, for the cap.
pub fn month_jst(ms: i64) -> String {
    let (y, m, _) =
        blastfurnace_proto::projects::civil_from_days((ms + 9 * 3_600_000).div_euclid(86_400_000));
    format!("{y:04}-{m:02}")
}

impl Ntt {
    fn yen_per_part(&self) -> i64 {
        self.0.cfg["yen_per_message"]
            .as_i64()
            .unwrap_or(DEFAULT_YEN_PER_PART)
    }

    /// The API key, from the settings or the Keychain.
    fn key(&self) -> Result<zeroize::Zeroizing<String>> {
        let k = self.0.s("api_key");
        match k.strip_prefix("keychain:") {
            Some(service) => {
                crate::hosting::refuse("a password from the Keychain")?;
                keychain(service)
            }
            None => {
                ensure!(!k.is_empty(), "NTT CPaaS has no API key");
                Ok(zeroize::Zeroizing::new(k.to_string()))
            }
        }
    }
}

/// A generic password from the login Keychain, by service name.
fn keychain(service: &str) -> Result<zeroize::Zeroizing<String>> {
    ensure!(cfg!(target_os = "macos"), "keychain: works on macOS only");
    ensure!(
        !service.is_empty()
            && service
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid: a keychain: name is letters, digits, dots, dashes and underscores"
    );
    let out = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .output()
        .context("couldn't run security")?;
    ensure!(
        out.status.success(),
        "no {service} password in the Keychain, or it is locked"
    );
    let v = zeroize::Zeroizing::new(String::from_utf8_lossy(&out.stdout).trim().to_string());
    ensure!(!v.is_empty(), "the {service} Keychain item is empty");
    Ok(v)
}

/// The cap for the NTT CPaaS channel, in yen.
pub fn monthly_cap(cfg: &Value) -> i64 {
    cfg["monthly_cap_yen"]
        .as_i64()
        .unwrap_or(DEFAULT_MONTHLY_CAP_YEN)
}

impl ChannelAdapter for Ntt {
    fn kind(&self) -> Kind {
        Kind::NttCpaas
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by: "HTTP Basic (generated webhook_password) on the channel's secret URL",
            threaded_replies: false,
            buttons: false,
            receipts: &["delivered"],
            max_len: MAX_LEN,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let pw = self.0.s("webhook_password");
        ensure!(!pw.is_empty(), "no webhook password");
        let got = h.header("authorization").unwrap_or("");
        ensure!(
            same(hook_auth(pw).as_bytes(), got.as_bytes()),
            "the Basic credentials don't match"
        );
        Ok(())
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        let (messages, statuses) = map(&h.json()?);
        Ok(Received {
            messages,
            statuses,
            ..Default::default()
        })
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            ensure!(
                japanese(&m.address),
                "NTT CPaaS sends to Japanese numbers (+81) only"
            );
            let key = self.key()?;
            let body = send_body(
                self.0.c("sender"),
                &m.address,
                &m.id,
                &m.text,
                &self.0.webhook_url,
            );
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!("{}/sms/3/messages", self.0.base))
                        .header("authorization", format!("App {}", key.as_str()))
                        .json(&body),
                )
                .await?;
            Ok(Sent {
                platform_id: sent(&v)?,
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            ensure!(
                !self.0.c("sender").is_empty(),
                "invalid: NTT CPaaS needs sender (the sender number NTT issued)"
            );
            ensure!(
                monthly_cap(&self.0.cfg) >= 0 && self.yen_per_part() > 0,
                "invalid: monthly_cap_yen is 0 or more and yen_per_message more than 0"
            );
            let key = self.key()?;
            self.0
                .send(
                    self.0
                        .h
                        .get(format!("{}/sms/3/logs?limit=1", self.0.base))
                        .header("authorization", format!("App {}", key.as_str())),
                )
                .await?;
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        format!(
            "Text {code} to {} to get urgent alerts by SMS (text stop to end them).",
            match self.0.c("sender") {
                "" => "the server's number",
                n => n,
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_numbers_and_parts() {
        assert!(good_host("abc-123.ibapi.nttcpaas.com"));
        assert!(!good_host("ibapi.nttcpaas.com"));
        assert!(!good_host("evil.example/x.ibapi.nttcpaas.com"));
        assert!(!good_host("abc.ibapi.nttcpaas.com.example.com"));
        assert!(japanese("+819012345678"));
        assert!(!japanese("+15550001111"));
        assert!(!japanese("09012345678"));
        assert_eq!(parts("hello"), 1);
        assert_eq!(parts(&"a".repeat(161)), 2);
        assert_eq!(parts(&"あ".repeat(70)), 1);
        assert_eq!(parts(&"あ".repeat(71)), 2);
        assert_eq!(parts(&"あ".repeat(135)), 3);
        assert_eq!(month_jst(1_798_729_200_000 - 1), "2026-12");
        // 2026-12-31T15:00Z is midnight on New Year's Day in Japan.
        assert_eq!(month_jst(1_798_729_200_000), "2027-01");
    }

    #[test]
    fn the_send_body() {
        let b = send_body(
            "0312345678",
            "+819012345678",
            "ob_1",
            "Server down",
            "https://bf.example/v1/channels/hook/ntt_cpaas/k",
        );
        let m = &b["messages"][0];
        assert_eq!(m["destinations"][0]["to"], "819012345678");
        assert_eq!(m["destinations"][0]["messageId"], "ob_1");
        assert_eq!(m["content"]["text"], "Server down");
        assert_eq!(
            m["webhooks"]["delivery"]["url"],
            "https://bf.example/v1/channels/hook/ntt_cpaas/k"
        );
        assert!(send_body("s", "+81", "i", "t", "http://x")["messages"][0]
            .get("webhooks")
            .is_none());
        let ok = json!({"bulkId": "b", "messages": [{"messageId": "m1",
            "status": {"groupName": "PENDING", "name": "PENDING_ACCEPTED"}}]});
        assert_eq!(sent(&ok).unwrap(), "m1");
        let no = json!({"messages": [{"messageId": "m2",
            "status": {"groupName": "REJECTED", "description": "number blocked"}}]});
        assert!(sent(&no)
            .unwrap_err()
            .to_string()
            .contains("number blocked"));
    }

    #[test]
    fn reports_and_inbound_texts() {
        let v = json!({"results": [
            {"messageId": "m1", "to": "819012345678",
             "status": {"groupName": "DELIVERED", "name": "DELIVERED_TO_HANDSET"},
             "error": {"name": "NO_ERROR"}},
            {"messageId": "m2", "status": {"groupName": "UNDELIVERABLE"},
             "error": {"name": "EC_ABSENT_SUBSCRIBER"}},
            {"messageId": "m3", "status": {"groupName": "PENDING"}},
            {"messageId": "m4", "from": "819012345678", "to": "81312345678",
             "text": "BFQ7KM2XPA", "receivedAt": "2026-12-25T10:00:00.000+0900"}
        ]});
        let (msgs, sts) = map(&v);
        assert_eq!(sts.len(), 2);
        assert_eq!(
            (sts[0].platform_id.as_str(), sts[0].status),
            ("m1", "delivered")
        );
        assert_eq!(sts[1].status, "failed");
        assert_eq!(
            sts[1].reason.as_deref(),
            Some("NTT CPaaS: EC_ABSENT_SUBSCRIBER")
        );
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            (
                msgs[0].address.as_str(),
                msgs[0].text.as_str(),
                msgs[0].id.as_str()
            ),
            ("+819012345678", "BFQ7KM2XPA", "m4")
        );
    }

    #[test]
    fn callbacks_need_the_password() {
        let n = Ntt(Conf::new(
            Kind::NttCpaas,
            json!({}),
            json!({"webhook_password": "pw-for-tests"}),
            "https://x.ibapi.nttcpaas.com",
            "",
        ));
        let mut h = Hook::default();
        assert!(n.verify(&h).is_err());
        h.headers.insert("authorization".into(), hook_auth("wrong"));
        assert!(n.verify(&h).is_err());
        h.headers
            .insert("authorization".into(), hook_auth("pw-for-tests"));
        assert!(n.verify(&h).is_ok());
        let none = Ntt(Conf::new(Kind::NttCpaas, json!({}), json!({}), "", ""));
        assert!(none.verify(&h).is_err());
    }
}
