// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Texts from apps to Korean numbers through SOLAPI (solapi.com), with the
//! customer's own account.
//!
//! In Korea a sender number has to be registered with the provider before
//! it may send (발신번호 사전등록), so `from` is a number registered on the
//! SOLAPI account, given in E.164 (`+8221234567`) and sent in the Korean
//! way (`021234567`). Requests carry `Authorization: HMAC-SHA256
//! apiKey=…, date=…, salt=…, signature=…`, the signature being the hex
//! HMAC-SHA256 of the date and salt, keyed with the API secret
//! (solapi.com/developers/api/authentication-api-key). A text goes out
//! with `POST /messages/v4/send-many/detail` and `{messages: [{to, from,
//! text}]}`; SOLAPI picks SMS or LMS by length, and lists any refusal in
//! `failedMessageList`.

use super::*;

pub const BASE: &str = "https://api.solapi.com";

pub struct Solapi(pub Conf);

/// A Korean number in E.164 in the Korean way: `+821012345678` is
/// `01012345678`.
pub fn domestic(e164: &str) -> Option<String> {
    let d = e164.strip_prefix("+82")?;
    ((7..=11).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) && !d.starts_with('0'))
        .then(|| format!("0{d}"))
}

/// The `Authorization` value for a request made at `date` with `salt`.
pub fn auth(key: &str, secret: &str, date: &str, salt: &str) -> String {
    let sig = hex::encode(hmac256(
        secret.as_bytes(),
        format!("{date}{salt}").as_bytes(),
    ));
    format!("HMAC-SHA256 apiKey={key}, date={date}, salt={salt}, signature={sig}")
}

/// The body of `POST /messages/v4/send-many/detail` for one text.
pub fn send_body(from: &str, to: &str, text: &str) -> Value {
    json!({"messages": [{"to": to, "from": from, "text": text}]})
}

/// The message id from a send's answer, or why SOLAPI refused it.
pub fn sent(v: &Value) -> Result<String> {
    if let Some(f) = v["failedMessageList"].as_array().and_then(|a| a.first()) {
        bail!(
            "SOLAPI refused the message: {}",
            f["statusMessage"]
                .as_str()
                .or(f["statusCode"].as_str())
                .unwrap_or("no reason given")
        );
    }
    Ok(sid(&v["messageList"][0]["messageId"]))
}

impl Solapi {
    fn header(&self) -> String {
        let salt = token(32);
        auth(
            self.0.c("api_key"),
            self.0.s("api_secret"),
            &textsend::iso_seconds(now_ms()),
            &salt,
        )
    }
}

impl ChannelAdapter for Solapi {
    fn kind(&self) -> Kind {
        Kind::Solapi
    }

    fn caps(&self) -> Caps {
        textsend::caps("sends only (HMAC-SHA256 with the API secret)", 2000)
    }

    fn verify(&self, _h: &Hook) -> Result<()> {
        textsend::no_hooks()
    }

    fn receive(&self, _h: &Hook) -> Result<Received> {
        textsend::no_hooks().map(|_| Received::default())
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let to = domestic(&m.address).context("SOLAPI sends to Korean numbers (+82) only")?;
            let from = m.from.as_deref().unwrap_or(self.0.c("from"));
            let from = domestic(from)
                .context("SOLAPI's from is a Korean number registered on the account")?;
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!("{}/messages/v4/send-many/detail", self.0.base))
                        .header("authorization", self.header())
                        .json(&send_body(&from, &to, &m.text)),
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
                domestic(self.0.c("from")).is_some(),
                "invalid: SOLAPI needs from, a Korean number registered on the account, in E.164 (+8221234567)"
            );
            ensure!(
                !self.0.c("api_key").is_empty() && !self.0.s("api_secret").is_empty(),
                "invalid: SOLAPI needs api_key and api_secret"
            );
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, _code: &str) -> String {
        textsend::no_link("SOLAPI")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn korean_numbers_are_written_the_korean_way() {
        assert_eq!(domestic("+821012345678").as_deref(), Some("01012345678"));
        assert_eq!(domestic("+8221234567").as_deref(), Some("021234567"));
        assert_eq!(domestic("+819012345678"), None);
        assert_eq!(domestic("+82010"), None);
    }

    #[test]
    fn the_signature_is_hmac_of_date_and_salt() {
        let a = auth("KEY", "secret", "2019-07-01T00:41:48Z", "abc");
        let want = hex::encode(hmac256(b"secret", b"2019-07-01T00:41:48Zabc"));
        assert_eq!(
            a,
            format!(
                "HMAC-SHA256 apiKey=KEY, date=2019-07-01T00:41:48Z, salt=abc, signature={want}"
            )
        );
    }

    #[test]
    fn a_refusal_in_the_answer_is_an_error() {
        let ok = json!({"messageList": [{"messageId": "M1", "statusCode": "2000"}], "failedMessageList": []});
        assert_eq!(sent(&ok).unwrap(), "M1");
        let no = json!({"failedMessageList": [{"statusCode": "1062", "statusMessage": "unregistered sender"}]});
        assert!(sent(&no)
            .unwrap_err()
            .to_string()
            .contains("unregistered sender"));
    }
}
