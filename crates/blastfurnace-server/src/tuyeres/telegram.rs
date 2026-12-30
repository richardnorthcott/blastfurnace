// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Telegram, through the Bot API (core.telegram.org/bots/api).
//!
//! The admin makes a bot with @BotFather and gives its token. Saving it
//! calls `getMe` (to learn the bot's username) and `setWebhook` with a
//! `secret_token`, which Telegram sends back on every update in the
//! `X-Telegram-Bot-Api-Secret-Token` header. Messages go out with
//! `sendMessage`; Done and Snooze are inline keyboard buttons whose
//! `callback_query` we acknowledge in the webhook's own answer
//! (`answerCallbackQuery`). A reply names the message it answers in
//! `reply_to_message`. Telegram reports no delivery or read receipts.

use super::*;

pub const BASE: &str = "https://api.telegram.org";

pub struct Telegram(pub Conf);

impl Telegram {
    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.0.base, self.0.s("token"))
    }

    async fn call(&self, method: &str, body: Value) -> Result<Value> {
        let v = self
            .0
            .send(self.0.h.post(self.url(method)).json(&body))
            .await?;
        ensure!(
            v["ok"].as_bool() == Some(true),
            "Telegram answered: {}",
            v["description"].as_str().unwrap_or("not ok")
        );
        Ok(v["result"].clone())
    }
}

/// The id a sent message is known by: unique only within its chat.
fn pid(chat: &Value, message: &Value) -> String {
    format!("{}:{}", super::sid(chat), super::sid(message))
}

fn is_group(chat: &Value) -> bool {
    matches!(chat["type"].as_str(), Some("group" | "supergroup"))
}

/// Maps one update (a message, or a button press) to an inbound message.
/// Only from a private chat: an answer goes where the message came from,
/// and a person's own nudges must never go to a group.
pub fn map_update(u: &Value) -> Option<(InMsg, Option<String>)> {
    if is_group(&u["message"]["chat"]) || is_group(&u["callback_query"]["message"]["chat"]) {
        return None;
    }
    if let Some(m) = u.get("message").filter(|m| m.is_object()) {
        let from = &m["from"];
        if from["is_bot"].as_bool() == Some(true) {
            return None;
        }
        let chat = &m["chat"]["id"];
        let text = m["text"].as_str().or(m["caption"].as_str())?.to_string();
        let name = [from["first_name"].as_str(), from["last_name"].as_str()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let reply_to = m["reply_to_message"]
            .get("message_id")
            .map(|id| pid(chat, id));
        return Some((
            InMsg {
                user: super::sid(&from["id"]),
                address: super::sid(chat),
                name,
                text,
                reply_to,
                button: None,
                id: format!("u{}", super::sid(&u["update_id"])),
                reply_token: None,
            },
            None,
        ));
    }
    if let Some(q) = u.get("callback_query").filter(|q| q.is_object()) {
        let chat = &q["message"]["chat"]["id"];
        return Some((
            InMsg {
                user: super::sid(&q["from"]["id"]),
                address: super::sid(chat),
                name: q["from"]["first_name"].as_str().unwrap_or("").into(),
                text: String::new(),
                reply_to: q["message"].get("message_id").map(|id| pid(chat, id)),
                button: q["data"].as_str().map(str::to_string),
                id: format!("u{}", super::sid(&u["update_id"])),
                reply_token: None,
            },
            q["id"].as_str().map(str::to_string),
        ));
    }
    None
}

/// The sendMessage body for a message.
pub fn message_body(m: &Outgoing) -> Value {
    let mut b = json!({"chat_id": m.address, "text": m.text, "link_preview_options": {"is_disabled": true}});
    if !m.buttons.is_empty() {
        let row: Vec<Value> = m
            .buttons
            .iter()
            .map(|(label, data)| json!({"text": label, "callback_data": data}))
            .collect();
        b["reply_markup"] = json!({"inline_keyboard": [row]});
    }
    b
}

impl ChannelAdapter for Telegram {
    fn kind(&self) -> Kind {
        Kind::Telegram
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by: "X-Telegram-Bot-Api-Secret-Token header",
            threaded_replies: true,
            buttons: true,
            receipts: &[],
            max_len: 4096,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let want = self.0.s("webhook_secret");
        let got = h.header("x-telegram-bot-api-secret-token").unwrap_or("");
        ensure!(
            !want.is_empty() && same(want.as_bytes(), got.as_bytes()),
            "the secret token doesn't match"
        );
        Ok(())
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        let u = h.json()?;
        let mut r = Received::default();
        if let Some((m, ack)) = map_update(&u) {
            r.messages.push(m);
            r.ack = ack;
        }
        Ok(r)
    }

    fn respond(&self, r: &Received, _answers: &[String]) -> Resp {
        // Stops the button's spinner; Telegram runs a method named in the answer.
        match &r.ack {
            Some(id) => {
                Resp::json(json!({"method": "answerCallbackQuery", "callback_query_id": id}))
            }
            None => Resp::json(json!({})),
        }
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let r = self.call("sendMessage", message_body(m)).await?;
            Ok(Sent {
                platform_id: pid(&r["chat"]["id"], &r["message_id"]),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            let me = self.call("getMe", json!({})).await?;
            self.call(
                "setWebhook",
                json!({"url": self.0.webhook_url, "secret_token": self.0.s("webhook_secret"),
                    "allowed_updates": ["message", "callback_query"]}),
            )
            .await?;
            Ok(json!({"bot_username": me["username"]}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("bot_username") {
            "" => format!("Send {code} to the server's Telegram bot."),
            u => format!("Open https://t.me/{u}?start={code}, or send {code} to @{u} on Telegram."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Telegram {
        Telegram(Conf::new(
            Kind::Telegram,
            json!({"bot_username": "kiln_bot"}),
            json!({"token": "123:abc", "webhook_secret": "s3cret"}),
            BASE,
            "",
        ))
    }

    #[test]
    fn maps_replies_and_buttons() {
        let u = json!({"update_id": 7, "message": {"message_id": 12, "from": {"id": 42, "is_bot": false, "first_name": "Aiko", "last_name": "Sato"},
            "chat": {"id": 42, "type": "private"}, "text": "looks good", "reply_to_message": {"message_id": 10, "chat": {"id": 42}}}});
        let (m, ack) = map_update(&u).unwrap();
        assert_eq!(m.user, "42");
        assert_eq!(m.address, "42");
        assert_eq!(m.name, "Aiko Sato");
        assert_eq!(m.reply_to.as_deref(), Some("42:10"));
        assert_eq!(m.id, "u7");
        assert!(ack.is_none());
        let u = json!({"update_id": 8, "callback_query": {"id": "cq1", "from": {"id": 42, "first_name": "Aiko"},
            "message": {"message_id": 10, "chat": {"id": 42}}, "data": "done:ob_1"}});
        let (m, ack) = map_update(&u).unwrap();
        assert_eq!(m.button.as_deref(), Some("done:ob_1"));
        assert_eq!(ack.as_deref(), Some("cq1"));
        let r = t().respond(
            &Received {
                ack,
                ..Default::default()
            },
            &[],
        );
        assert!(r.body.contains("answerCallbackQuery"));
        // Bots and updates without text are ignored.
        assert!(map_update(&json!({"update_id": 9, "message": {"from": {"id": 1, "is_bot": true}, "chat": {"id": 1}, "text": "x"}})).is_none());
        assert!(map_update(&json!({"update_id": 9, "edited_message": {}})).is_none());
    }

    #[test]
    fn buttons_become_an_inline_keyboard() {
        let b = message_body(&Outgoing {
            address: "42".into(),
            text: "hi".into(),
            buttons: vec![("Done".into(), "done:ob_1".into())],
            ..Default::default()
        });
        assert_eq!(
            b["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
            "done:ob_1"
        );
        assert_eq!(b["chat_id"], "42");
    }

    #[test]
    fn checks_the_secret_token() {
        let mut h = Hook::default();
        assert!(t().verify(&h).is_err());
        h.headers
            .insert("x-telegram-bot-api-secret-token".into(), "wrong".into());
        assert!(t().verify(&h).is_err());
        h.headers
            .insert("x-telegram-bot-api-secret-token".into(), "s3cret".into());
        assert!(t().verify(&h).is_ok());
        assert!(t()
            .how_to_link("BF12345678")
            .contains("t.me/kiln_bot?start=BF12345678"));
    }
}
