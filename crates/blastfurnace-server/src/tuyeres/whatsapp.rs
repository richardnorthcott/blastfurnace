// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! WhatsApp, through the WhatsApp Business Cloud API (Meta's Graph API).
//!
//! The admin gives the business phone number's id, a system user access
//! token, the Meta app's secret, and (to message people who haven't
//! written lately) an approved message template. In the app's dashboard
//! they set the callback URL and the verify token the server answers with.
//!
//! - Meta checks the callback with a GET (`hub.mode=subscribe`,
//!   `hub.verify_token`, `hub.challenge`): we answer the challenge when the
//!   token matches.
//! - Every POST carries `X-Hub-Signature-256: sha256=<HMAC-SHA256 of the
//!   body with the app secret>`.
//! - Messages are `entry[].changes[].value.messages[]`; a reply to one of
//!   ours names it in `context.id`. Receipts are `value.statuses[]`: sent,
//!   delivered, read or failed (with `errors`).
//! - The customer service window: free-form messages only within 24 hours
//!   of the person's last message. Outside it only an approved template may
//!   be sent; ours takes the message as its one body parameter. With no
//!   template set, the message fails over to the person's next channel.

use super::*;

pub const BASE: &str = "https://graph.facebook.com";
const VERSION: &str = "v24.0";
/// Most characters in a template's text parameter.
const PARAM_MAX: usize = 1000;

pub struct WhatsApp(pub Conf);

impl WhatsApp {
    fn url(&self) -> String {
        let v = match self.0.c("api_version") {
            "" => VERSION,
            v => v,
        };
        format!("{}/{v}/{}", self.0.base, self.0.c("phone_number_id"))
    }
}

/// The body of a message: free text inside the window, the template outside.
pub fn message_body(m: &Outgoing, template: &str, language: &str) -> Result<Value> {
    if m.in_window {
        return Ok(
            json!({"messaging_product": "whatsapp", "recipient_type": "individual", "to": m.address,
            "type": "text", "text": {"preview_url": false, "body": m.text}}),
        );
    }
    ensure!(
        !template.is_empty(),
        "outside WhatsApp's 24-hour window, and no approved template is set"
    );
    // Template parameters can't hold newlines or long text.
    let flat: String = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat: String = flat.chars().take(PARAM_MAX).collect();
    Ok(
        json!({"messaging_product": "whatsapp", "recipient_type": "individual", "to": m.address, "type": "template",
        "template": {"name": template, "language": {"code": if language.is_empty() { "en" } else { language }},
            "components": [{"type": "body", "parameters": [{"type": "text", "text": flat}]}]}}),
    )
}

/// Messages and receipts out of a webhook.
pub fn map(v: &Value) -> (Vec<InMsg>, Vec<StatusUpdate>) {
    let (mut msgs, mut sts) = (vec![], vec![]);
    for e in v["entry"].as_array().into_iter().flatten() {
        for c in e["changes"].as_array().into_iter().flatten() {
            let val = &c["value"];
            let names: HashMap<String, String> = val["contacts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    (
                        c["wa_id"].as_str().unwrap_or("").to_string(),
                        c["profile"]["name"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect();
            for m in val["messages"].as_array().into_iter().flatten() {
                let from = m["from"].as_str().unwrap_or("").to_string();
                let (text, button) = match m["type"].as_str() {
                    Some("text") => (m["text"]["body"].as_str().unwrap_or(""), None),
                    Some("button") => (m["button"]["text"].as_str().unwrap_or(""), None),
                    Some("interactive") => (
                        m["interactive"]["button_reply"]["title"]
                            .as_str()
                            .unwrap_or(""),
                        m["interactive"]["button_reply"]["id"]
                            .as_str()
                            .map(str::to_string),
                    ),
                    _ => continue,
                };
                if from.is_empty() {
                    continue;
                }
                msgs.push(InMsg {
                    name: names.get(&from).cloned().unwrap_or_default(),
                    address: from.clone(),
                    user: from,
                    text: text.to_string(),
                    reply_to: m["context"]["id"].as_str().map(str::to_string),
                    button,
                    id: m["id"].as_str().unwrap_or("").to_string(),
                    reply_token: None,
                });
            }
            for s in val["statuses"].as_array().into_iter().flatten() {
                let status = match s["status"].as_str() {
                    Some("sent") => "sent",
                    Some("delivered") => "delivered",
                    Some("read") => "read",
                    Some("failed") => "failed",
                    _ => continue,
                };
                let e = &s["errors"][0];
                let reason = e["error_data"]["details"]
                    .as_str()
                    .or(e["message"].as_str())
                    .or(e["title"].as_str())
                    .map(|r| format!("{} ({})", r, super::sid(&e["code"])));
                sts.push(StatusUpdate {
                    platform_id: s["id"].as_str().unwrap_or("").to_string(),
                    status,
                    reason,
                });
            }
        }
    }
    (msgs, sts)
}

impl ChannelAdapter for WhatsApp {
    fn kind(&self) -> Kind {
        Kind::WhatsApp
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by: "X-Hub-Signature-256 (HMAC-SHA256, app secret)",
            threaded_replies: true,
            buttons: false,
            receipts: &["delivered", "read"],
            max_len: 4096,
            window_hours: Some(24),
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        if h.method == "GET" {
            let want = self.0.s("verify_token");
            let got = h
                .query
                .get("hub.verify_token")
                .map(String::as_str)
                .unwrap_or("");
            ensure!(
                !want.is_empty() && same(want.as_bytes(), got.as_bytes()),
                "the verify token doesn't match"
            );
            return Ok(());
        }
        let secret = self.0.s("app_secret");
        ensure!(!secret.is_empty(), "no app secret");
        let got = h
            .header("x-hub-signature-256")
            .and_then(|v| v.strip_prefix("sha256="))
            .and_then(|v| hex::decode(v).ok())
            .unwrap_or_default();
        ensure!(
            same(&hmac256(secret.as_bytes(), &h.body), &got),
            "the signature doesn't match"
        );
        Ok(())
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        if h.method == "GET" {
            ensure!(
                h.query.get("hub.mode").map(String::as_str) == Some("subscribe"),
                "invalid: not a subscription check"
            );
            return Ok(Received {
                immediate: Some(Resp {
                    status: 200,
                    content_type: "text/plain",
                    body: h.query.get("hub.challenge").cloned().unwrap_or_default(),
                }),
                ..Default::default()
            });
        }
        let (messages, statuses) = map(&h.json()?);
        Ok(Received {
            messages,
            statuses,
            ..Default::default()
        })
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let body = message_body(m, self.0.c("template"), self.0.c("template_language"))?;
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!("{}/messages", self.url()))
                        .bearer_auth(self.0.s("access_token"))
                        .json(&body),
                )
                .await?;
            Ok(Sent {
                platform_id: v["messages"][0]["id"].as_str().unwrap_or("").to_string(),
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
                        .get(format!("{}?fields=display_phone_number", self.url()))
                        .bearer_auth(self.0.s("access_token")),
                )
                .await?;
            Ok(match v["display_phone_number"].as_str() {
                Some(p) => json!({"display_phone": p}),
                None => json!({}),
            })
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("display_phone") {
            "" => format!("Send {code} to the server's WhatsApp number."),
            p => format!("Send {code} on WhatsApp to {p}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w() -> WhatsApp {
        WhatsApp(Conf::new(
            Kind::WhatsApp,
            json!({"phone_number_id": "106"}),
            json!({"app_secret": "appsecret", "verify_token": "vt"}),
            BASE,
            "",
        ))
    }

    #[test]
    fn checks_signatures_and_the_challenge() {
        let body = br#"{"object":"whatsapp_business_account","entry":[]}"#;
        let mut h = Hook {
            method: "POST".into(),
            body: body.to_vec(),
            ..Default::default()
        };
        assert!(w().verify(&h).is_err());
        h.headers.insert(
            "x-hub-signature-256".into(),
            format!("sha256={}", hex::encode(hmac256(b"appsecret", body))),
        );
        assert!(w().verify(&h).is_ok());
        h.headers
            .insert("x-hub-signature-256".into(), "sha256=00".into());
        assert!(w().verify(&h).is_err());
        let mut g = Hook {
            method: "GET".into(),
            ..Default::default()
        };
        g.query.insert("hub.mode".into(), "subscribe".into());
        g.query.insert("hub.challenge".into(), "1158201444".into());
        g.query.insert("hub.verify_token".into(), "nope".into());
        assert!(w().verify(&g).is_err());
        g.query.insert("hub.verify_token".into(), "vt".into());
        assert!(w().verify(&g).is_ok());
        assert_eq!(
            w().receive(&g).unwrap().immediate.unwrap().body,
            "1158201444"
        );
    }

    #[test]
    fn maps_messages_and_statuses() {
        let v = json!({"object": "whatsapp_business_account", "entry": [{"id": "WABA", "changes": [{"field": "messages", "value": {
            "messaging_product": "whatsapp", "metadata": {"display_phone_number": "15550001111", "phone_number_id": "106"},
            "contacts": [{"profile": {"name": "Aiko"}, "wa_id": "819012345678"}],
            "messages": [{"from": "819012345678", "id": "wamid.IN1", "timestamp": "1", "type": "text", "text": {"body": "snooze 2h"},
                "context": {"from": "15550001111", "id": "wamid.OUT1"}},
                {"from": "819012345678", "id": "wamid.IN2", "timestamp": "1", "type": "image", "image": {}}],
            "statuses": [{"id": "wamid.OUT1", "status": "read", "timestamp": "2", "recipient_id": "819012345678"},
                {"id": "wamid.OUT2", "status": "failed", "timestamp": "2", "recipient_id": "819012345678",
                 "errors": [{"code": 131047, "title": "Re-engagement message", "message": "Re-engagement message"}]}]}}]}]});
        let (m, s) = map(&v);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].user, "819012345678");
        assert_eq!(m[0].name, "Aiko");
        assert_eq!(m[0].reply_to.as_deref(), Some("wamid.OUT1"));
        assert_eq!(s[0].status, "read");
        assert_eq!(s[1].status, "failed");
        assert!(s[1].reason.as_deref().unwrap().contains("131047"));
    }

    #[test]
    fn templates_outside_the_window() {
        let mut m = Outgoing {
            address: "819012345678".into(),
            text: "⏰ reminder:\ncheck the glaze".into(),
            in_window: true,
            ..Default::default()
        };
        assert_eq!(message_body(&m, "", "").unwrap()["type"], "text");
        m.in_window = false;
        assert!(message_body(&m, "", "").is_err());
        let b = message_body(&m, "bf_notice", "ja").unwrap();
        assert_eq!(b["type"], "template");
        assert_eq!(b["template"]["language"]["code"], "ja");
        assert_eq!(
            b["template"]["components"][0]["parameters"][0]["text"],
            "⏰ reminder: check the glaze"
        );
    }
}
