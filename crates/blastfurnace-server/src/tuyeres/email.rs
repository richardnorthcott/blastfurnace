// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Email, kept simple: the server hands each message to a mail relay's
//! HTTP endpoint (`send_url`) as JSON, and the relay posts mail it
//! receives back to the channel's webhook.
//!
//! Out: `POST send_url` with `{from, to, subject, text, message_id,
//! headers}` and, if a `send_token` is set, `Authorization: Bearer`. The
//! Message-ID is `<outbox id@blastfurnace>`, so a reply's In-Reply-To
//! names what it answers.
//!
//! In: the relay posts `{from, to?, subject?, text, in_reply_to?,
//! message_id?}`, signed with the channel's inbound secret:
//! `X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the body>`. The
//! relay must only pass on mail that passed SPF/DKIM/DMARC: the server
//! believes the From address it is given.

use super::*;

pub struct Email(pub Conf);

/// The address inside `Name <addr>`, lowercased.
pub fn address_of(from: &str) -> String {
    let a = match (from.rfind('<'), from.rfind('>')) {
        (Some(i), Some(j)) if i < j => &from[i + 1..j],
        _ => from,
    };
    a.trim().to_ascii_lowercase()
}

/// The new part of a reply: up to the quoted original.
pub fn new_part(text: &str) -> String {
    let mut out = vec![];
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('>')
            || (t.starts_with("On ") && t.ends_with("wrote:"))
            || t == "-- "
            || t.starts_with("-----Original Message-----")
        {
            break;
        }
        out.push(l);
    }
    out.join("\n").trim().to_string()
}

fn message_id(id: &str) -> String {
    format!("<{id}@blastfurnace>")
}

/// A message for project mail (`crate::mail`): it goes out through the
/// same relay, with its own From name, Reply-To and threading headers.
#[derive(Debug, Clone, Default)]
pub struct MailOut {
    /// The display name shown with the channel's `from` address.
    pub from_name: String,
    pub to: String,
    pub subject: String,
    pub text: String,
    /// `<id@domain>`.
    pub message_id: String,
    pub reply_to: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
}

impl Email {
    /// Sends one project mail; answers its Message-ID. Errors starting
    /// `retry:` are worth trying again.
    pub async fn send_mail(&self, m: &MailOut) -> Result<String> {
        self.send_mail_with(m, &[]).await
    }

    /// As `send_mail`, with more header fields (such as
    /// `List-Unsubscribe`); they can't replace the ones it sets.
    pub async fn send_mail_with(&self, m: &MailOut, extra: &[(String, String)]) -> Result<String> {
        let from = self.0.c("from");
        ensure!(from.contains('@'), "the email channel has no from address");
        let name: String = m
            .from_name
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '<' | '>'))
            .take(80)
            .collect();
        let from = if name.trim().is_empty() {
            from.to_string()
        } else {
            format!("\"{}\" <{from}>", name.trim())
        };
        let mut headers = json!({"Message-ID": m.message_id, "Auto-Submitted": "auto-generated"});
        if let Some(r) = &m.in_reply_to {
            headers["In-Reply-To"] = json!(r);
        }
        if !m.references.is_empty() {
            headers["References"] = json!(m.references.join(" "));
        }
        for (k, v) in extra {
            if headers.get(k).is_none()
                && !k.contains(['\r', '\n', ':'])
                && !v.contains(['\r', '\n'])
            {
                headers[k.as_str()] = json!(v);
            }
        }
        let body = json!({"from": from, "to": m.to, "subject": m.subject, "text": m.text,
            "message_id": m.message_id, "reply_to": m.reply_to, "headers": headers});
        let mut rb = self.0.h.post(&self.0.base).json(&body);
        if !self.0.s("send_token").is_empty() {
            rb = rb.bearer_auth(self.0.s("send_token"));
        }
        self.0.send(rb).await?;
        Ok(m.message_id.clone())
    }
}

impl ChannelAdapter for Email {
    fn kind(&self) -> Kind {
        Kind::Email
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by:
                "X-Blastfurnace-Signature (HMAC-SHA256, inbound secret); the relay checks SPF/DKIM",
            threaded_replies: true,
            buttons: false,
            receipts: &[],
            max_len: 100_000,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let secret = self.0.s("inbound_secret");
        ensure!(!secret.is_empty(), "no inbound secret");
        let got = h
            .header("x-blastfurnace-signature")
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
        let v = h.json()?;
        let from = address_of(v["from"].as_str().unwrap_or(""));
        ensure!(from.contains('@'), "invalid: no from address");
        let reply_to = v["in_reply_to"]
            .as_str()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        let name = v["from"]
            .as_str()
            .and_then(|f| f.split('<').next())
            .map(|n| n.trim().trim_matches('"').to_string())
            .unwrap_or_default();
        Ok(Received {
            messages: vec![InMsg {
                address: from.clone(),
                user: from,
                name,
                text: new_part(v["text"].as_str().unwrap_or("")),
                reply_to,
                button: None,
                id: v["message_id"].as_str().unwrap_or("").to_string(),
                reply_token: None,
            }],
            ..Default::default()
        })
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let mid = message_id(&m.id);
            let mut body = json!({"from": self.0.c("from"), "to": m.address, "subject": m.subject, "text": m.text,
                "message_id": mid, "headers": {"Message-ID": mid, "Auto-Submitted": "auto-generated"}});
            let inbound = self.0.c("inbound_address");
            if !inbound.is_empty() {
                body["reply_to"] = json!(inbound);
            }
            let mut rb = self.0.h.post(&self.0.base).json(&body);
            if !self.0.s("send_token").is_empty() {
                rb = rb.bearer_auth(self.0.s("send_token"));
            }
            self.0.send(rb).await?;
            Ok(Sent {
                platform_id: mid,
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            ensure!(
                self.0.c("from").contains('@'),
                "invalid: email needs from, the address mail comes from"
            );
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("inbound_address") {
            "" => format!("Email {code} to the server's address."),
            a => format!("Email {code} to {a} from the address you want mail at."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_signed_reply() {
        let e = Email(Conf::new(
            Kind::Email,
            json!({}),
            json!({"inbound_secret": "k"}),
            "",
            "",
        ));
        let body = json!({"from": "\"Aiko Sato\" <Aiko@Example.com>", "text": "Looks good.\n\nOn Tue, Blastfurnace wrote:\n> nudge",
            "in_reply_to": "<ob_1@blastfurnace>", "message_id": "<m1@example.com>"})
        .to_string();
        let mut h = Hook {
            body: body.clone().into_bytes(),
            ..Default::default()
        };
        assert!(e.verify(&h).is_err());
        h.headers.insert(
            "x-blastfurnace-signature".into(),
            format!("sha256={}", hex::encode(hmac256(b"k", body.as_bytes()))),
        );
        assert!(e.verify(&h).is_ok());
        let m = &e.receive(&h).unwrap().messages[0];
        assert_eq!(m.user, "aiko@example.com");
        assert_eq!(m.name, "Aiko Sato");
        assert_eq!(m.text, "Looks good.");
        assert_eq!(m.reply_to.as_deref(), Some("<ob_1@blastfurnace>"));
        assert_eq!(message_id("ob_1"), "<ob_1@blastfurnace>");
    }
}
