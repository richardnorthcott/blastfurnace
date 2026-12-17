// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! SMS through Twilio's Programmable Messaging API (twilio.com/docs).
//!
//! The admin gives the account SID, auth token, and a sending number (or a
//! messaging service SID), and sets the number's "A message comes in"
//! webhook to the URL the server shows. Messages go out with `POST
//! /2010-04-01/Accounts/{sid}/Messages.json` (form fields `To`, `From` or
//! `MessagingServiceSid`, `Body`, `StatusCallback`); the status callback
//! comes back to the same URL with `MessageSid` and `MessageStatus`
//! (queued, sent, delivered, undelivered, failed, read).
//!
//! Twilio signs each webhook with `X-Twilio-Signature`: Base64 of the
//! HMAC-SHA1, keyed with the auth token, of the full URL it called followed
//! by every POST parameter's name and value, sorted by name. The server
//! checks it against its public URL, so that must be the address Twilio
//! calls. SMS has no threads, so a reply answers the last message sent.

use super::*;
use base64::Engine as _;

pub const BASE: &str = "https://api.twilio.com";

pub struct Twilio(pub Conf);

/// Twilio's signature for a POST to `url` with form `params`.
pub fn signature(auth_token: &str, url: &str, params: &[(String, String)]) -> String {
    use hmac::{Hmac, Mac};
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort();
    let mut data = url.to_string();
    for (k, v) in sorted {
        data.push_str(k);
        data.push_str(v);
    }
    let mut m =
        Hmac::<sha1::Sha1>::new_from_slice(auth_token.as_bytes()).expect("hmac takes any key");
    m.update(data.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

fn form(body: &[u8]) -> Vec<(String, String)> {
    serde_urlencoded::from_bytes(body).unwrap_or_default()
}

/// A message or a status callback, from a webhook's form.
pub fn map(params: &[(String, String)]) -> (Option<InMsg>, Option<StatusUpdate>) {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let sid = get("MessageSid")
        .or(get("SmsSid"))
        .unwrap_or("")
        .to_string();
    if let (Some(st), None) = (get("MessageStatus"), get("Body")) {
        let status = match st {
            "sent" => "sent",
            "delivered" => "delivered",
            "read" => "read",
            "undelivered" | "failed" => "failed",
            _ => return (None, None),
        };
        let reason = get("ErrorCode").map(|c| format!("Twilio error {c}"));
        return (
            None,
            Some(StatusUpdate {
                platform_id: sid,
                status,
                reason,
            }),
        );
    }
    let from = get("From").unwrap_or("").to_string();
    if from.is_empty() {
        return (None, None);
    }
    (
        Some(InMsg {
            user: from.clone(),
            address: from,
            name: String::new(),
            text: get("Body").unwrap_or("").to_string(),
            reply_to: None,
            button: None,
            id: sid,
            reply_token: None,
        }),
        None,
    )
}

impl ChannelAdapter for Twilio {
    fn kind(&self) -> Kind {
        Kind::Sms
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by: "X-Twilio-Signature (HMAC-SHA1, auth token)",
            threaded_replies: false,
            buttons: false,
            receipts: &["delivered"],
            max_len: 1600,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let token = self.0.s("auth_token");
        ensure!(!token.is_empty(), "no auth token");
        let want = signature(token, &h.url, &form(&h.body));
        let got = h.header("x-twilio-signature").unwrap_or("");
        ensure!(
            same(want.as_bytes(), got.as_bytes()),
            "the signature doesn't match"
        );
        Ok(())
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        let (m, s) = map(&form(&h.body));
        Ok(Received {
            messages: m.into_iter().collect(),
            statuses: s.into_iter().collect(),
            ..Default::default()
        })
    }

    fn respond(&self, _r: &Received, _answers: &[String]) -> Resp {
        // An empty TwiML answer: replies go out through the API, with receipts.
        Resp {
            status: 200,
            content_type: "text/xml",
            body: r#"<?xml version="1.0" encoding="UTF-8"?><Response></Response>"#.into(),
        }
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let sid = self.0.c("account_sid");
            let mut f: Vec<(&str, &str)> = vec![("To", &m.address), ("Body", &m.text)];
            match self.0.c("messaging_service_sid") {
                "" => f.push(("From", self.0.c("from"))),
                ms => f.push(("MessagingServiceSid", ms)),
            }
            if self.0.webhook_url.starts_with("https://") {
                f.push(("StatusCallback", &self.0.webhook_url));
            }
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!(
                            "{}/2010-04-01/Accounts/{sid}/Messages.json",
                            self.0.base
                        ))
                        .basic_auth(sid, Some(self.0.s("auth_token")))
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(serde_urlencoded::to_string(&f)?),
                )
                .await?;
            Ok(Sent {
                platform_id: v["sid"].as_str().unwrap_or("").to_string(),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            ensure!(
                !self.0.c("from").is_empty() || !self.0.c("messaging_service_sid").is_empty(),
                "invalid: SMS needs from (a Twilio number) or messaging_service_sid"
            );
            let sid = self.0.c("account_sid");
            self.0
                .send(
                    self.0
                        .h
                        .get(format!("{}/2010-04-01/Accounts/{sid}.json", self.0.base))
                        .basic_auth(sid, Some(self.0.s("auth_token"))),
                )
                .await?;
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("from") {
            "" => format!("Text {code} to the server's number."),
            n => format!("Text {code} to {n}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn signs_like_twilio() {
        // The parameters of Twilio's example (webhooks-security); the value
        // computed independently with Python's hmac and hashlib.sha1.
        let params = p(&[
            ("CallSid", "CA1234567890ABCDE"),
            ("Caller", "+12349013030"),
            ("Digits", "1234"),
            ("From", "+12349013030"),
            ("To", "+18005551212"),
        ]);
        assert_eq!(
            signature(
                "12345",
                "https://mycompany.com/myapp.php?foo=1&bar=2",
                &params
            ),
            "0/KCTR6DLpKmkAf8muzZqo1nDgQ="
        );
        let t = Twilio(Conf::new(
            Kind::Sms,
            json!({}),
            json!({"auth_token": "12345"}),
            BASE,
            "",
        ));
        let body = serde_urlencoded::to_string(&params).unwrap();
        let mut h = Hook {
            url: "https://mycompany.com/myapp.php?foo=1&bar=2".into(),
            body: body.into_bytes(),
            ..Default::default()
        };
        assert!(t.verify(&h).is_err());
        h.headers.insert(
            "x-twilio-signature".into(),
            "0/KCTR6DLpKmkAf8muzZqo1nDgQ=".into(),
        );
        assert!(t.verify(&h).is_ok());
        h.url = "https://mycompany.com/other".into();
        assert!(t.verify(&h).is_err());
    }

    #[test]
    fn maps_messages_and_statuses() {
        let (m, s) = map(&p(&[
            ("MessageSid", "SM1"),
            ("From", "+819012345678"),
            ("To", "+15550001111"),
            ("Body", "done"),
        ]));
        let m = m.unwrap();
        assert!(s.is_none());
        assert_eq!(
            (m.user.as_str(), m.text.as_str(), m.id.as_str()),
            ("+819012345678", "done", "SM1")
        );
        let (m, s) = map(&p(&[
            ("MessageSid", "SM2"),
            ("MessageStatus", "undelivered"),
            ("ErrorCode", "30003"),
        ]));
        assert!(m.is_none());
        let s = s.unwrap();
        assert_eq!(s.status, "failed");
        assert_eq!(s.reason.as_deref(), Some("Twilio error 30003"));
        let (_, s) = map(&p(&[("MessageSid", "SM2"), ("MessageStatus", "delivered")]));
        assert_eq!(s.unwrap().status, "delivered");
    }
}
