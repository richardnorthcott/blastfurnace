// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Matrix, through the client-server API (spec.matrix.org) with a bot
//! account's access token.
//!
//! Matrix has no webhooks for clients, so the server polls `/sync`. The bot
//! joins rooms it's invited to; a person invites it to a direct chat and
//! sends their link code there, and that room is where their messages go
//! (`PUT /rooms/{room}/send/m.room.message/{txn}`, the outbox id as the
//! transaction id so a retry can't send twice). A rich reply names the
//! event it answers in `m.relates_to.m.in_reply_to.event_id`, and the
//! person's read receipts (`m.receipt`) mark our messages read. The first
//! sync only learns where "now" is, so old history isn't replayed.

use super::*;

pub struct Matrix(pub Conf);

/// Room ids and event ids go in paths.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Drops the quoted fallback (lines starting `> ` and the blank line after)
/// that older clients put at the top of a reply.
pub fn strip_fallback(body: &str) -> String {
    let mut lines = body.lines().peekable();
    let mut quoted = false;
    while lines.peek().is_some_and(|l| l.starts_with('>')) {
        lines.next();
        quoted = true;
    }
    if quoted && lines.peek().is_some_and(|l| l.trim().is_empty()) {
        lines.next();
    }
    lines.collect::<Vec<_>>().join("\n")
}

/// Messages, receipts and invites out of a sync answer.
pub fn map_sync(v: &Value, me: &str) -> (Vec<InMsg>, Vec<StatusUpdate>, Vec<String>) {
    let (mut msgs, mut sts) = (vec![], vec![]);
    let invites: Vec<String> = v["rooms"]["invite"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(rooms) = v["rooms"]["join"].as_object() {
        for (room, r) in rooms {
            for e in r["timeline"]["events"].as_array().into_iter().flatten() {
                let sender = e["sender"].as_str().unwrap_or("");
                if e["type"] != "m.room.message" || sender == me || sender.is_empty() {
                    continue;
                }
                let c = &e["content"];
                if !matches!(c["msgtype"].as_str(), Some("m.text" | "m.notice")) {
                    continue;
                }
                msgs.push(InMsg {
                    user: sender.to_string(),
                    address: room.clone(),
                    name: String::new(),
                    text: strip_fallback(c["body"].as_str().unwrap_or("")),
                    reply_to: c["m.relates_to"]["m.in_reply_to"]["event_id"]
                        .as_str()
                        .map(str::to_string),
                    button: None,
                    id: e["event_id"].as_str().unwrap_or("").to_string(),
                    reply_token: None,
                });
            }
            for e in r["ephemeral"]["events"].as_array().into_iter().flatten() {
                if e["type"] != "m.receipt" {
                    continue;
                }
                for (event, kinds) in e["content"].as_object().into_iter().flatten() {
                    let readers = kinds["m.read"]
                        .as_object()
                        .into_iter()
                        .chain(kinds["m.read.private"].as_object())
                        .flat_map(|o| o.keys());
                    if readers.into_iter().any(|u| u != me) {
                        sts.push(StatusUpdate {
                            platform_id: event.clone(),
                            status: "read",
                            reason: None,
                        });
                    }
                }
            }
        }
    }
    (msgs, sts, invites)
}

/// Whether a room's joined members are the bot and this person, no more.
fn only_these(v: &Value, me: &str, person: &str) -> bool {
    v["joined"].as_object().is_some_and(|j| {
        me != person && j.len() == 2 && j.contains_key(me) && j.contains_key(person)
    })
}

impl Matrix {
    fn url(&self, path: &str) -> String {
        format!("{}/_matrix/client/v3{path}", self.0.base)
    }

    /// Whether only the bot and this person are in a room. What goes to a
    /// person must not be read by others, whoever joined since.
    async fn alone_with(&self, room: &str, person: &str) -> Result<bool> {
        let v = self
            .0
            .send(
                self.0
                    .h
                    .get(self.url(&format!("/rooms/{}/joined_members", enc(room))))
                    .bearer_auth(self.0.s("access_token")),
            )
            .await?;
        Ok(only_these(&v, self.0.c("user_id"), person))
    }
}

impl ChannelAdapter for Matrix {
    fn kind(&self) -> Kind {
        Kind::Matrix
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "poll",
            verified_by: "the homeserver, over TLS (polled with the bot's token)",
            threaded_replies: true,
            buttons: false,
            receipts: &["read"],
            max_len: 16_000,
            window_hours: None,
        }
    }

    fn verify(&self, _h: &Hook) -> Result<()> {
        bail!("Matrix is polled, not called")
    }

    fn receive(&self, _h: &Hook) -> Result<Received> {
        bail!("Matrix is polled, not called")
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            ensure!(
                self.alone_with(&m.address, &m.person).await?,
                "others are in that Matrix room; write to the bot in a room of your own with it"
            );
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .put(self.url(&format!(
                            "/rooms/{}/send/m.room.message/{}",
                            enc(&m.address),
                            enc(&m.id)
                        )))
                        .bearer_auth(self.0.s("access_token"))
                        .json(&json!({"msgtype": "m.text", "body": m.text})),
                )
                .await?;
            Ok(Sent {
                platform_id: v["event_id"].as_str().unwrap_or("").to_string(),
                address: None,
            })
        })
    }

    fn poll<'a>(&'a self, cursor: Option<&'a str>) -> Fut<'a, Polled> {
        Box::pin(async move {
            let filter = r#"{"room":{"timeline":{"limit":50},"state":{"lazy_load_members":true}},"presence":{"not_types":["*"]},"account_data":{"not_types":["*"]}}"#;
            let mut url = format!("{}?timeout=0&filter={}", self.url("/sync"), enc(filter));
            if let Some(c) = cursor {
                url.push_str(&format!("&since={}", enc(c)));
            }
            let v = self
                .0
                .send(self.0.h.get(url).bearer_auth(self.0.s("access_token")))
                .await?;
            let next = v["next_batch"].as_str().unwrap_or("").to_string();
            let (msgs, statuses, invites) = map_sync(&v, self.0.c("user_id"));
            for room in invites {
                // Joining is best effort; the invite comes again next time.
                let _ = self
                    .0
                    .send(
                        self.0
                            .h
                            .post(self.url(&format!("/rooms/{}/join", enc(&room))))
                            .bearer_auth(self.0.s("access_token"))
                            .json(&json!({})),
                    )
                    .await;
            }
            if cursor.is_none() {
                // The first sync: where now is, without the history.
                return Ok(Polled {
                    cursor: next,
                    ..Default::default()
                });
            }
            // Only what is said to the bot in private is a message to it;
            // its answers would go where the message came from.
            let mut private: HashMap<(String, String), bool> = HashMap::new();
            let mut kept = vec![];
            for m in msgs {
                let key = (m.address.clone(), m.user.clone());
                let ok = match private.get(&key) {
                    Some(ok) => *ok,
                    None => {
                        let ok = match self.alone_with(&m.address, &m.user).await {
                            Ok(ok) => ok,
                            // Not answering now: read again next time.
                            Err(e) if e.to_string().starts_with("retry:") => return Err(e),
                            Err(_) => false,
                        };
                        private.insert(key, ok);
                        ok
                    }
                };
                if ok {
                    kept.push(m);
                }
            }
            Ok(Polled {
                messages: kept,
                statuses,
                cursor: next,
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
                        .get(self.url("/account/whoami"))
                        .bearer_auth(self.0.s("access_token")),
                )
                .await?;
            Ok(json!({"user_id": v["user_id"]}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("user_id") {
            "" => format!("Start a direct chat with the server's Matrix bot and send it {code}."),
            u => format!("Start a direct chat with {u} on Matrix and send it {code}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_a_sync() {
        let v = json!({"next_batch": "s2", "rooms": {
            "invite": {"!new:example.org": {}},
            "join": {"!dm:example.org": {
                "timeline": {"events": [
                    {"type": "m.room.message", "sender": "@aiko:example.org", "event_id": "$in1",
                     "content": {"msgtype": "m.text", "body": "> <@bf:example.org> nudge\n\nlooks fine",
                        "m.relates_to": {"m.in_reply_to": {"event_id": "$out1"}}}},
                    {"type": "m.room.message", "sender": "@bf:example.org", "event_id": "$out2", "content": {"msgtype": "m.text", "body": "mine"}},
                    {"type": "m.room.member", "sender": "@aiko:example.org", "event_id": "$m", "content": {}}]},
                "ephemeral": {"events": [{"type": "m.receipt", "content": {
                    "$out1": {"m.read": {"@aiko:example.org": {"ts": 1}}},
                    "$out2": {"m.read": {"@bf:example.org": {"ts": 1}}}}}]}}}}});
        let (m, s, inv) = map_sync(&v, "@bf:example.org");
        assert_eq!(inv, vec!["!new:example.org".to_string()]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].text, "looks fine");
        assert_eq!(m[0].address, "!dm:example.org");
        assert_eq!(m[0].reply_to.as_deref(), Some("$out1"));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].platform_id, "$out1");
        assert_eq!(enc("!dm:example.org"), "%21dm%3Aexample.org");
        assert_eq!(strip_fallback("plain"), "plain");
    }

    #[test]
    fn private_is_the_bot_and_the_person_only() {
        let is = |who: &[&str]| {
            let j: serde_json::Map<String, Value> =
                who.iter().map(|w| (w.to_string(), json!({}))).collect();
            only_these(&json!({ "joined": j }), "@bf:x", "@aiko:x")
        };
        assert!(is(&["@bf:x", "@aiko:x"]));
        assert!(!is(&["@bf:x", "@aiko:x", "@ken:x"]));
        // Aiko left, and someone else is there.
        assert!(!is(&["@bf:x", "@ken:x"]));
        assert!(!is(&["@bf:x"]));
        assert!(!only_these(&json!({}), "@bf:x", "@aiko:x"));
    }
}
