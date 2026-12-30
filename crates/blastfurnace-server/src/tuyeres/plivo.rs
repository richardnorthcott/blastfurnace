// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Texts from apps through Plivo (plivo.com/docs/messaging/api/message),
//! with the customer's own account.
//!
//! The admin gives the account's `auth_id` and `auth_token` (HTTP Basic)
//! and `from`, a number or sender ID on the account. A text goes out with
//! `POST /v1/Account/{auth_id}/Message/` and `{src, dst, text}`; Plivo
//! answers 202 with `message_uuid`, a list. Setting it up reads the
//! account (`GET /v1/Account/{auth_id}/`), which sends nothing.

use super::*;

pub const BASE: &str = "https://api.plivo.com";

pub struct Plivo(pub Conf);

/// The body of `POST /v1/Account/{auth_id}/Message/` for one text.
pub fn send_body(from: &str, to_e164: &str, text: &str) -> Value {
    json!({"src": from, "dst": to_e164, "text": text})
}

/// An auth ID: letters and digits, so it is safe in the path.
pub fn good_id(id: &str) -> bool {
    (10..=40).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Plivo {
    fn account(&self) -> Result<(&str, String)> {
        let id = self.0.c("auth_id");
        ensure!(
            good_id(id),
            "invalid: auth_id is the Plivo account's Auth ID"
        );
        Ok((id, textsend::basic(id, self.0.s("auth_token"))))
    }
}

impl ChannelAdapter for Plivo {
    fn kind(&self) -> Kind {
        Kind::Plivo
    }

    fn caps(&self) -> Caps {
        textsend::caps("sends only (HTTP Basic with the Auth ID and token)", 1600)
    }

    fn verify(&self, _h: &Hook) -> Result<()> {
        textsend::no_hooks()
    }

    fn receive(&self, _h: &Hook) -> Result<Received> {
        textsend::no_hooks().map(|_| Received::default())
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let (id, auth) = self.account()?;
            let from = m.from.as_deref().unwrap_or(self.0.c("from"));
            ensure!(!from.is_empty(), "Plivo has no from number");
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!("{}/v1/Account/{id}/Message/", self.0.base))
                        .header("authorization", auth)
                        .json(&send_body(from, &m.address, &m.text)),
                )
                .await?;
            Ok(Sent {
                platform_id: sid(&v["message_uuid"][0]),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            ensure!(
                !self.0.c("from").is_empty(),
                "invalid: Plivo needs from (a number or sender ID on the account)"
            );
            let (id, auth) = self.account()?;
            self.0
                .send(
                    self.0
                        .h
                        .get(format!("{}/v1/Account/{id}/", self.0.base))
                        .header("authorization", auth),
                )
                .await?;
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, _code: &str) -> String {
        textsend::no_link("Plivo")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_src_dst_and_text() {
        assert_eq!(
            send_body("+14155550100", "+14155550123", "hi"),
            json!({"src": "+14155550100", "dst": "+14155550123", "text": "hi"})
        );
    }

    #[test]
    fn only_a_plain_auth_id_goes_in_the_path() {
        assert!(good_id("MAXXXXXXXXXXXXXXXXXX"));
        assert!(!good_id("MA/../../x"));
        assert!(!good_id(""));
        let p = Plivo(Conf::new(
            Kind::Plivo,
            json!({"auth_id": "a/b"}),
            json!({}),
            BASE,
            "",
        ));
        assert!(p.account().is_err());
    }
}
