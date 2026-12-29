// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Texts from apps through Amazon's AWS End User Messaging SMS
//! (`SendTextMessage`, docs.aws.amazon.com/pinpoint/latest/apireference_smsvoicev2/),
//! with the customer's own AWS account.
//!
//! The admin gives an access key that may only send texts (an IAM user
//! or role with `sms-voice:SendTextMessage` and nothing else is best):
//! `access_key_id`, `secret_access_key`, and the `region`. `from` is
//! optional: an origination number, sender ID or pool the account has;
//! left out, AWS picks one. `configuration_set` names one for its event
//! logs. Requests go to `https://sms-voice.{region}.amazonaws.com/` as
//! JSON 1.0 with `X-Amz-Target: PinpointSMSVoiceV2.SendTextMessage`,
//! signed with Signature Version 4 ([`sign`]), here so no AWS SDK is
//! needed.

use super::*;
use sha2::{Digest, Sha256};

const SERVICE: &str = "sms-voice";
const TARGET: &str = "PinpointSMSVoiceV2";

pub struct AwsSms(pub Conf);

/// An AWS region name, such as `ap-northeast-1`.
pub fn good_region(r: &str) -> bool {
    (5..=25).contains(&r.len())
        && r.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The API address for a region.
pub fn base_for(region: &str) -> String {
    format!("https://{SERVICE}.{region}.amazonaws.com")
}

/// The body of `SendTextMessage` for one text.
pub fn send_body(to_e164: &str, from: &str, text: &str, config_set: &str) -> Value {
    let mut b = json!({
        "DestinationPhoneNumber": to_e164,
        "MessageBody": text,
        "MessageType": "TRANSACTIONAL",
    });
    if !from.is_empty() {
        b["OriginationIdentity"] = json!(from);
    }
    if !config_set.is_empty() {
        b["ConfigurationSetName"] = json!(config_set);
    }
    b
}

/// `20261229T130509Z` and `20261229`.
pub fn amz_dates(ms: i64) -> (String, String) {
    let (y, mo, d, h, mi, s) = textsend::utc(ms);
    let day = format!("{y:04}{mo:02}{d:02}");
    (format!("{day}T{h:02}{mi:02}{s:02}Z"), day)
}

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Signature Version 4 for one request: the `Authorization` value.
/// `headers` are lowercase names with their values, every one signed;
/// `query` is already in canonical form (empty here).
#[allow(clippy::too_many_arguments)]
pub fn sign(
    key_id: &str,
    secret: &str,
    region: &str,
    service: &str,
    amz_date: &str,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> String {
    let mut h: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    h.sort();
    let canon_headers: String = h.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed = h
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canon = format!(
        "{method}\n{path}\n{query}\n{canon_headers}\n{signed}\n{}",
        sha_hex(body)
    );
    let day = &amz_date[..8];
    let scope = format!("{day}/{region}/{service}/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha_hex(canon.as_bytes())
    );
    let mut k = hmac256(format!("AWS4{secret}").as_bytes(), day.as_bytes());
    for part in [region, service, "aws4_request"] {
        k = hmac256(&k, part.as_bytes());
    }
    let sig = hex::encode(hmac256(&k, to_sign.as_bytes()));
    format!("AWS4-HMAC-SHA256 Credential={key_id}/{scope}, SignedHeaders={signed}, Signature={sig}")
}

impl AwsSms {
    /// Calls one action of the API.
    async fn call(&self, action: &str, body: &Value) -> Result<Value> {
        let region = self.0.c("region");
        ensure!(
            good_region(region),
            "invalid: region is an AWS region, such as ap-northeast-1"
        );
        let host = self
            .0
            .base
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .to_string();
        let target = format!("{TARGET}.{action}");
        let body = body.to_string();
        let (amz_date, _) = amz_dates(now_ms());
        let ct = "application/x-amz-json-1.0";
        let auth = sign(
            self.0.c("access_key_id"),
            self.0.s("secret_access_key"),
            region,
            SERVICE,
            &amz_date,
            "POST",
            "/",
            "",
            &[
                ("content-type", ct),
                ("host", &host),
                ("x-amz-date", &amz_date),
                ("x-amz-target", &target),
            ],
            body.as_bytes(),
        );
        let r = self
            .0
            .h
            .post(format!("{}/", self.0.base))
            .header("content-type", ct)
            .header("x-amz-date", &amz_date)
            .header("x-amz-target", &target)
            .header("authorization", auth)
            .body(body)
            .send()
            .await
            .map_err(|e| anyhow!("retry: Amazon SMS didn't answer: {}", e.without_url()))?;
        let status = r.status().as_u16();
        let v: Value =
            serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or(Value::Null);
        answer(status, &v)
    }
}

/// What an answer means: its JSON, or the error to give. A number that
/// opted out with Amazon (Amazon keeps STOP replies to its numbers in
/// the account's opt-out list) is a refusal, as a STOP kept here is.
pub fn answer(status: u16, v: &Value) -> Result<Value> {
    let why = v["Message"]
        .as_str()
        .or(v["message"].as_str())
        .unwrap_or("no reason given");
    let kind = v["__type"].as_str().unwrap_or("");
    match status {
        200..=299 => Ok(v.clone()),
        _ if v["Reason"]
            .as_str()
            .is_some_and(|r| r.contains("OPTED_OUT")) =>
        {
            bail!("forbidden: that number opted out of texts (Amazon's opt-out list)")
        }
        429 | 500..=599 => bail!("retry: Amazon SMS answered {status}; trying again later"),
        _ => bail!(
            "Amazon SMS answered {status}: {} {}",
            kind.rsplit('#').next().unwrap_or(kind),
            crate::forge::clip(why, 200)
        ),
    }
}

impl ChannelAdapter for AwsSms {
    fn kind(&self) -> Kind {
        Kind::AwsSms
    }

    fn caps(&self) -> Caps {
        textsend::caps("sends only (AWS Signature Version 4)", 1600)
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
            let v = self
                .call(
                    "SendTextMessage",
                    &send_body(&m.address, from, &m.text, self.0.c("configuration_set")),
                )
                .await?;
            Ok(Sent {
                platform_id: sid(&v["MessageId"]),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        // Reading the account's settings sends nothing; a key that may only
        // send texts can be refused here, so that isn't counted against it.
        Box::pin(async move {
            match self.call("DescribeAccountAttributes", &json!({})).await {
                Err(e) if e.to_string().contains("AccessDenied") => Ok(json!({})),
                r => r.map(|_| json!({})),
            }
        })
    }

    fn how_to_link(&self, _code: &str) -> String {
        textsend::no_link("Amazon SMS")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AWS's published Signature Version 4 example ("get-vanilla" in the
    /// signature test suite).
    #[test]
    fn signing_matches_aws_s_own_example() {
        let a = sign(
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "us-east-1",
            "service",
            "20150830T123600Z",
            "GET",
            "/",
            "",
            &[
                ("host", "example.amazonaws.com"),
                ("x-amz-date", "20150830T123600Z"),
            ],
            b"",
        );
        assert_eq!(
            a,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[test]
    fn a_text_names_its_number_and_leaves_out_what_isnt_set() {
        assert_eq!(
            send_body("+819012345678", "", "hi", ""),
            json!({"DestinationPhoneNumber": "+819012345678", "MessageBody": "hi", "MessageType": "TRANSACTIONAL"})
        );
        let b = send_body("+1", "Syrup", "hi", "logs");
        assert_eq!(
            (&b["OriginationIdentity"], &b["ConfigurationSetName"]),
            (&json!("Syrup"), &json!("logs"))
        );
    }

    #[test]
    fn an_opted_out_number_is_a_refusal() {
        let v = json!({"__type": "ConflictException", "Message": "opted out", "Reason": "DESTINATION_PHONE_NUMBER_OPTED_OUT"});
        assert!(answer(409, &v)
            .unwrap_err()
            .to_string()
            .starts_with("forbidden:"));
        let v = json!({"__type": "com.amazon#ValidationException", "Message": "bad number"});
        let e = answer(400, &v).unwrap_err().to_string();
        assert!(
            e.contains("ValidationException") && e.contains("bad number"),
            "{e}"
        );
        assert!(answer(503, &json!({}))
            .unwrap_err()
            .to_string()
            .starts_with("retry:"));
        assert_eq!(
            answer(200, &json!({"MessageId": "m"})).unwrap()["MessageId"],
            "m"
        );
    }

    #[test]
    fn regions_and_dates() {
        assert!(good_region("ap-northeast-1") && good_region("us-east-1"));
        assert!(!good_region("evil.example.com/") && !good_region("US-EAST-1"));
        assert_eq!(
            base_for("ap-northeast-2"),
            "https://sms-voice.ap-northeast-2.amazonaws.com"
        );
        assert_eq!(
            amz_dates(1_798_549_509_500),
            ("20261229T130509Z".to_string(), "20261229".to_string())
        );
    }
}
