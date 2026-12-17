// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Discord, through a bot's REST API and an interactions endpoint
//! (docs.discord.com/developers).
//!
//! Discord delivers ordinary messages to bots only over its Gateway (a
//! websocket); this server takes what comes in as interactions instead,
//! which Discord posts to a URL: the slash commands `/link code`,
//! `/reply text`, `/done` and `/snooze for`, and the Done and Snooze buttons
//! on nudges. Saving the adapter registers the commands (as global
//! commands usable in DMs); the admin pastes the webhook URL as the
//! application's Interactions Endpoint URL in the Developer Portal.
//!
//! Every interaction is signed: `X-Signature-Ed25519` over
//! `X-Signature-Timestamp` followed by the raw body, with the
//! application's public key. Bad signatures get a 401 (Discord checks
//! this when the URL is saved). PING (type 1) is answered with PONG; the
//! answer to anything else is an ephemeral message (flags 64).
//!
//! Messages go out as DMs: `POST /users/@me/channels` opens (or finds) the
//! DM channel, `POST /channels/{id}/messages` sends, with the bot token.

use super::*;

pub const BASE: &str = "https://discord.com/api/v10";
/// Signatures older than this are refused.
const MAX_AGE_SECS: i64 = 600;

pub struct Discord(pub Conf);

impl Discord {
    fn auth(&self) -> String {
        format!("Bot {}", self.0.s("bot_token"))
    }
}

/// Checks a Discord signature.
pub fn check(public_key_hex: &str, timestamp: &str, body: &[u8], sig_hex: &str) -> Result<()> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let key: [u8; 32] = hex::decode(public_key_hex.trim())
        .ok()
        .and_then(|k| k.try_into().ok())
        .context("the public key isn't 32 bytes of hex")?;
    let key = VerifyingKey::from_bytes(&key).context("that isn't an Ed25519 public key")?;
    let sig: [u8; 64] = hex::decode(sig_hex.trim())
        .ok()
        .and_then(|s| s.try_into().ok())
        .context("no signature")?;
    let mut msg = timestamp.as_bytes().to_vec();
    msg.extend_from_slice(body);
    key.verify(&msg, &Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("the signature doesn't match"))
}

/// The person and what they asked, from an interaction.
pub fn map(v: &Value) -> Option<InMsg> {
    let user = if v["user"].is_object() {
        &v["user"]
    } else {
        &v["member"]["user"]
    };
    let id = super::sid(&user["id"]);
    if id.is_empty() {
        return None;
    }
    let opt = |name: &str| {
        v["data"]["options"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["name"] == name)
            .map(|o| super::sid(&o["value"]))
            .unwrap_or_default()
    };
    let (text, button, reply_to) = match v["type"].as_i64() {
        Some(2) => match v["data"]["name"].as_str()? {
            "link" => (opt("code"), None, None),
            "reply" => (opt("text"), None, None),
            "done" => ("done".to_string(), None, None),
            "snooze" => (
                format!("snooze {}", opt("for")).trim().to_string(),
                None,
                None,
            ),
            _ => return None,
        },
        Some(3) => (
            String::new(),
            v["data"]["custom_id"].as_str().map(str::to_string),
            v["message"]["id"].as_str().map(str::to_string),
        ),
        _ => return None,
    };
    Some(InMsg {
        user: id.clone(),
        address: id,
        name: user["global_name"]
            .as_str()
            .or(user["username"].as_str())
            .unwrap_or("")
            .to_string(),
        text,
        reply_to,
        button,
        id: super::sid(&v["id"]),
        reply_token: None,
    })
}

/// The slash commands, as registered.
pub fn commands() -> Value {
    let ctx = json!({"integration_types": [0, 1], "contexts": [0, 1, 2]});
    let cmd = |name: &str, desc: &str, opts: Value| {
        let mut c = json!({"name": name, "type": 1, "description": desc, "options": opts});
        for (k, v) in ctx.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    };
    json!([
        cmd(
            "link",
            "Link your Blastfurnace account with a code from the app",
            json!([{"type": 3, "name": "code", "description": "The code Blastfurnace gave you", "required": true}])
        ),
        cmd(
            "reply",
            "Comment on the post of the last message Blastfurnace sent you",
            json!([{"type": 3, "name": "text", "description": "What to say", "required": true}])
        ),
        cmd("done", "Mark the last nudge done", json!([])),
        cmd(
            "snooze",
            "Snooze the last nudge",
            json!([{"type": 3, "name": "for", "description": "How long, such as 2h or 1d", "required": false}])
        ),
    ])
}

impl ChannelAdapter for Discord {
    fn kind(&self) -> Kind {
        Kind::Discord
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "interactions",
            verified_by: "X-Signature-Ed25519 (application public key)",
            threaded_replies: false,
            buttons: true,
            receipts: &[],
            max_len: 2000,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let ts = h.header("x-signature-timestamp").unwrap_or("");
        let age = now_ms() / 1000 - ts.parse::<i64>().unwrap_or(0);
        ensure!(age.abs() <= MAX_AGE_SECS, "the timestamp is too old");
        check(
            self.0.c("public_key"),
            ts,
            &h.body,
            h.header("x-signature-ed25519").unwrap_or(""),
        )
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        let v = h.json()?;
        if v["type"].as_i64() == Some(1) {
            return Ok(Received {
                immediate: Some(Resp::json(json!({"type": 1}))),
                ..Default::default()
            });
        }
        Ok(Received {
            messages: map(&v).into_iter().collect(),
            ..Default::default()
        })
    }

    fn respond(&self, r: &Received, answers: &[String]) -> Resp {
        let text = if answers.is_empty() {
            if r.messages.is_empty() {
                "Blastfurnace doesn't know that command.".to_string()
            } else {
                "Link your account first: ask Blastfurnace for a code, then use /link.".to_string()
            }
        } else {
            answers.join("\n")
        };
        Resp::json(
            json!({"type": 4, "data": {"content": text, "flags": 64, "allowed_mentions": {"parse": []}}}),
        )
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            // The address is the person's user id until we know their DM channel.
            let (channel, learnt) = match m.address.strip_prefix("dm:") {
                Some(c) => (c.split(':').next().unwrap_or("").to_string(), None),
                None => {
                    let v = self
                        .0
                        .send(
                            self.0
                                .h
                                .post(format!("{}/users/@me/channels", self.0.base))
                                .header("Authorization", self.auth())
                                .json(&json!({"recipient_id": m.address})),
                        )
                        .await?;
                    let c = super::sid(&v["id"]);
                    ensure!(!c.is_empty(), "Discord didn't open a DM channel");
                    (c.clone(), Some(format!("dm:{c}:{}", m.address)))
                }
            };
            let mut body = json!({"content": m.text, "allowed_mentions": {"parse": []}});
            if !m.buttons.is_empty() {
                let bs: Vec<Value> = m
                    .buttons
                    .iter()
                    .map(|(label, data)| json!({"type": 2, "style": 2, "label": label, "custom_id": data}))
                    .collect();
                body["components"] = json!([{"type": 1, "components": bs}]);
            }
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!("{}/channels/{channel}/messages", self.0.base))
                        .header("Authorization", self.auth())
                        .json(&body),
                )
                .await?;
            Ok(Sent {
                platform_id: super::sid(&v["id"]),
                address: learnt,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            check_key(self.0.c("public_key"))?;
            let me = self
                .0
                .send(
                    self.0
                        .h
                        .get(format!("{}/users/@me", self.0.base))
                        .header("Authorization", self.auth()),
                )
                .await?;
            self.0
                .send(
                    self.0
                        .h
                        .put(format!(
                            "{}/applications/{}/commands",
                            self.0.base,
                            self.0.c("application_id")
                        ))
                        .header("Authorization", self.auth())
                        .json(&commands()),
                )
                .await?;
            Ok(json!({"bot_username": me["username"]}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        format!(
            "In a DM with the server's Discord bot (or any channel it's in), use /link code:{code}"
        )
    }
}

fn check_key(k: &str) -> Result<()> {
    ensure!(
        hex::decode(k.trim())
            .map(|b| b.len() == 32)
            .unwrap_or(false),
        "invalid: public_key is the application's public key (64 hex characters)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn checks_ed25519_signatures() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = hex::encode(sk.verifying_key().to_bytes());
        let ts = (now_ms() / 1000).to_string();
        let body = br#"{"type":1}"#;
        let mut msg = ts.as_bytes().to_vec();
        msg.extend_from_slice(body);
        let sig = hex::encode(sk.sign(&msg).to_bytes());
        assert!(check(&pk, &ts, body, &sig).is_ok());
        assert!(check(&pk, &ts, br#"{"type":2}"#, &sig).is_err());
        assert!(check(&pk, "1", body, &sig).is_err());
        let d = Discord(Conf::new(
            Kind::Discord,
            json!({"public_key": pk}),
            json!({}),
            BASE,
            "",
        ));
        let mut h = Hook {
            body: body.to_vec(),
            ..Default::default()
        };
        h.headers.insert("x-signature-timestamp".into(), ts);
        h.headers.insert("x-signature-ed25519".into(), sig);
        assert!(d.verify(&h).is_ok());
        let r = d.receive(&h).unwrap();
        assert_eq!(r.immediate.unwrap().body, r#"{"type":1}"#);
        // An old timestamp is refused even with a good signature.
        let old = "1600000000";
        let mut msg = old.as_bytes().to_vec();
        msg.extend_from_slice(body);
        h.headers.insert("x-signature-timestamp".into(), old.into());
        h.headers.insert(
            "x-signature-ed25519".into(),
            hex::encode(sk.sign(&msg).to_bytes()),
        );
        assert!(d.verify(&h).is_err());
    }

    #[test]
    fn maps_commands_and_buttons() {
        let v = json!({"id": "i1", "type": 2, "data": {"name": "link", "options": [{"name": "code", "type": 3, "value": "BF7KM2XPAB"}]},
            "user": {"id": "80351110224678912", "username": "aiko", "global_name": "Aiko"}});
        let m = map(&v).unwrap();
        assert_eq!(m.text, "BF7KM2XPAB");
        assert_eq!(m.user, "80351110224678912");
        assert_eq!(m.name, "Aiko");
        let v = json!({"id": "i2", "type": 2, "data": {"name": "snooze", "options": [{"name": "for", "type": 3, "value": "2h"}]},
            "member": {"user": {"id": "8035", "username": "aiko"}}});
        assert_eq!(map(&v).unwrap().text, "snooze 2h");
        let v = json!({"id": "i3", "type": 3, "data": {"custom_id": "done:ob_1", "component_type": 2},
            "message": {"id": "m9"}, "user": {"id": "8035"}});
        let m = map(&v).unwrap();
        assert_eq!(m.button.as_deref(), Some("done:ob_1"));
        assert_eq!(m.reply_to.as_deref(), Some("m9"));
        let d = Discord(Conf::new(Kind::Discord, json!({}), json!({}), BASE, ""));
        let r = d.respond(&Received::default(), &["Marked done.".into()]);
        assert!(r.body.contains("\"flags\":64") && r.body.contains("Marked done."));
        assert_eq!(commands().as_array().unwrap().len(), 4);
    }
}
