// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Texts from apps through Vonage's Messages API
//! (developer.vonage.com/en/api/messages), with the customer's own account.
//!
//! The admin gives the account's `api_key` and `api_secret` (Basic auth,
//! which the Messages API takes beside JWT) and `from`, a number or
//! sender name the account may send from. A text goes out with `POST
//! /v1/messages` and `{message_type: "text", channel: "sms", to, from,
//! text, client_ref}`, numbers without the `+`; Vonage answers 202 with
//! `message_uuid`. The older SMS API (`rest.nexmo.com/sms/json`) is in
//! legacy mode, so it isn't used.

use super::*;

pub const BASE: &str = "https://api.nexmo.com";

pub struct Vonage(pub Conf);

/// The body of `POST /v1/messages` for one text.
pub fn send_body(from: &str, to_e164: &str, id: &str, text: &str) -> Value {
    json!({
        "message_type": "text",
        "channel": "sms",
        "to": to_e164.trim_start_matches('+'),
        "from": from.trim_start_matches('+'),
        "text": text,
        "client_ref": id,
    })
}

impl ChannelAdapter for Vonage {
    fn kind(&self) -> Kind {
        Kind::Vonage
    }

    fn caps(&self) -> Caps {
        textsend::caps("sends only (Basic auth with the API key and secret)", 1600)
    }

    fn verify(&self, _h: &Hook) -> Result<()> {
        textsend::no_hooks()
    }

    fn receive(&self, _h: &Hook) -> Result<Received> {
        textsend::no_hooks().map(|_| Received::default())
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let from = m.from.as_deref().unwrap_or(self.0.c("from"));
            ensure!(!from.is_empty(), "Vonage has no from number");
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!("{}/v1/messages", self.0.base))
                        .header(
                            "authorization",
                            textsend::basic(self.0.c("api_key"), self.0.s("api_secret")),
                        )
                        .json(&send_body(from, &m.address, &m.id, &m.text)),
                )
                .await?;
            Ok(Sent {
                platform_id: sid(&v["message_uuid"]),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        // Vonage has no plain call to try the key with that sends nothing,
        // so the first text says whether it is right.
        Box::pin(async move {
            ensure!(
                !self.0.c("from").is_empty(),
                "invalid: Vonage needs from (a number or sender name on the account)"
            );
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, _code: &str) -> String {
        textsend::no_link("Vonage")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_goes_to_the_messages_api_without_plus_signs() {
        let b = send_body("+14155550100", "+819012345678", "sm_1", "hello");
        assert_eq!(
            b,
            json!({"message_type": "text", "channel": "sms", "to": "819012345678",
                   "from": "14155550100", "text": "hello", "client_ref": "sm_1"})
        );
        // A sender name stays as it is.
        assert_eq!(send_body("Syrup", "+1", "x", "y")["from"], "Syrup");
    }

    #[test]
    fn it_takes_no_webhooks() {
        let v = Vonage(Conf::new(Kind::Vonage, json!({}), json!({}), BASE, ""));
        assert!(v.verify(&Hook::default()).is_err());
        assert_eq!(v.caps().inbound, "none");
    }
}
