// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! LINE, through the Messaging API (developers.line.biz).
//!
//! The admin makes a Messaging API channel in the LINE Developers Console
//! and gives its channel secret and a long-lived channel access token, and
//! sets the webhook URL there. Each webhook carries `x-line-signature`: the
//! Base64 HMAC-SHA256 of the body with the channel secret. Messages go out
//! with the push API (`/v2/bot/message/push`, with an `X-Line-Retry-Key`
//! so a retry can't send twice); answers to a person who just wrote use
//! their reply token (`/v2/bot/message/reply`, which doesn't count against
//! the monthly push quota). A person quoting one of our messages sends its
//! id as `quotedMessageId`; our ids come back in `sentMessages`. LINE
//! reports no delivery or read receipts to bots.

use super::*;
use base64::Engine as _;

pub const BASE: &str = "https://api.line.me";

pub struct Line(pub Conf);

/// LINE's signature for a body.
pub fn signature(secret: &str, body: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(hmac256(secret.as_bytes(), body))
}

/// A random UUID (version 4), as LINE wants for the retry key.
fn retry_key() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// Text messages from people, out of a webhook's events.
pub fn map_events(v: &Value) -> Vec<InMsg> {
    let mut out = vec![];
    for e in v["events"].as_array().into_iter().flatten() {
        if e["type"] != "message" || e["message"]["type"] != "text" || e["source"]["type"] != "user"
        {
            continue;
        }
        let user = e["source"]["userId"].as_str().unwrap_or("").to_string();
        if user.is_empty() {
            continue;
        }
        out.push(InMsg {
            address: user.clone(),
            user,
            name: String::new(),
            text: e["message"]["text"].as_str().unwrap_or("").to_string(),
            reply_to: e["message"]["quotedMessageId"].as_str().map(str::to_string),
            button: None,
            id: e["webhookEventId"]
                .as_str()
                .or(e["message"]["id"].as_str())
                .unwrap_or("")
                .to_string(),
            reply_token: e["replyToken"].as_str().map(str::to_string),
        });
    }
    out
}

impl ChannelAdapter for Line {
    fn kind(&self) -> Kind {
        Kind::Line
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by: "x-line-signature (HMAC-SHA256, channel secret)",
            threaded_replies: true,
            buttons: false,
            receipts: &[],
            max_len: 5000,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let secret = self.0.s("channel_secret");
        ensure!(!secret.is_empty(), "no channel secret");
        let got = h.header("x-line-signature").unwrap_or("");
        ensure!(
            same(signature(secret, &h.body).as_bytes(), got.as_bytes()),
            "the signature doesn't match"
        );
        Ok(())
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        Ok(Received {
            messages: map_events(&h.json()?),
            ..Default::default()
        })
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let messages = json!([{"type": "text", "text": m.text}]);
            let token = self.0.s("channel_access_token");
            let mut v = None;
            if let Some(rt) = &m.reply_token {
                // Reply tokens are short-lived; fall back to a push.
                v = self
                    .0
                    .send(
                        self.0
                            .h
                            .post(format!("{}/v2/bot/message/reply", self.0.base))
                            .bearer_auth(token)
                            .json(&json!({"replyToken": rt, "messages": messages})),
                    )
                    .await
                    .ok();
            }
            let v = match v {
                Some(v) => v,
                None => {
                    self.0
                        .send(
                            self.0
                                .h
                                .post(format!("{}/v2/bot/message/push", self.0.base))
                                .bearer_auth(token)
                                .header("X-Line-Retry-Key", retry_key())
                                .json(&json!({"to": m.address, "messages": messages})),
                        )
                        .await?
                }
            };
            Ok(Sent {
                platform_id: v["sentMessages"][0]["id"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .get(format!("{}/v2/bot/info", self.0.base))
                        .bearer_auth(self.0.s("channel_access_token")),
                )
                .await?;
            Ok(json!({"basic_id": v["basicId"]}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("basic_id") {
            "" => format!("Add the server's LINE account as a friend and send it {code}."),
            id => format!(
                "Add {id} as a friend on LINE (https://line.me/R/ti/p/{id}) and send it {code}."
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_checks() {
        let l = Line(Conf::new(
            Kind::Line,
            json!({}),
            json!({"channel_secret": "shh"}),
            BASE,
            "",
        ));
        let body = br#"{"events":[]}"#;
        let mut h = Hook {
            body: body.to_vec(),
            ..Default::default()
        };
        assert!(l.verify(&h).is_err());
        h.headers
            .insert("x-line-signature".into(), signature("shh", body));
        assert!(l.verify(&h).is_ok());
        h.body = br#"{"events":[1]}"#.to_vec();
        assert!(l.verify(&h).is_err());
        // Base64 of a 32-byte HMAC.
        assert_eq!(signature("shh", body).len(), 44);
    }

    #[test]
    fn maps_text_messages_with_quotes() {
        let v = json!({"destination": "U0", "events": [
            {"type": "message", "message": {"type": "text", "id": "m1", "text": "on it", "quotedMessageId": "s9", "quoteToken": "q"},
             "webhookEventId": "ev1", "deliveryContext": {"isRedelivery": false}, "timestamp": 1,
             "source": {"type": "user", "userId": "Uaiko"}, "replyToken": "rt1", "mode": "active"},
            {"type": "follow", "source": {"type": "user", "userId": "Uaiko"}},
            {"type": "message", "message": {"type": "sticker", "id": "m2"}, "source": {"type": "user", "userId": "Uaiko"}},
            {"type": "message", "message": {"type": "text", "id": "m3", "text": "hi"}, "source": {"type": "group", "groupId": "G", "userId": "Uaiko"}}]});
        let m = map_events(&v);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].user, "Uaiko");
        assert_eq!(m[0].reply_to.as_deref(), Some("s9"));
        assert_eq!(m[0].reply_token.as_deref(), Some("rt1"));
        assert_eq!(m[0].id, "ev1");
        let k = retry_key();
        assert_eq!(k.len(), 36);
        assert_eq!(&k[14..15], "4");
    }
}
