// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! SMS through Twilio's Programmable Messaging API (twilio.com/docs).
//!
//! The admin gives the account SID, auth token, and a sending number (or a
//! messaging service SID), and sets the number's "A message comes in"
//! webhook to the URL the server shows. Messages go out with `POST
//! /2010-04-01/Accounts/{sid}/Messages.json` (form fields `To`, `From` or
//! `MessagingServiceSid`, `Body`, `StatusCallback`); the status callback
//! comes back to the same URL with `MessageSid` and `MessageStatus`
//! (queued, sent, delivered, undelivered, failed, read).
//!
//! Twilio signs each webhook with `X-Twilio-Signature`: Base64 of the
//! HMAC-SHA1, keyed with the auth token, of the full URL it called followed
//! by every POST parameter's name and value, sorted by name. The server
//! checks it against its public URL, so that must be the address Twilio
//! calls. SMS has no threads, so a reply answers the last message sent.

use super::*;
use base64::Engine as _;

pub const BASE: &str = "https://api.twilio.com";
/// Content templates (RCS buttons) live on their own host.
pub const CONTENT_BASE: &str = "https://content.twilio.com";
/// RCS shows at most this many suggested replies.
pub const MAX_RCS_BUTTONS: usize = 11;

/// Whether RCS is on: `rcs: true` and a Messaging Service that has an RCS
/// sender (Twilio tries RCS first and falls back to SMS by itself).
fn rcs(c: &Conf) -> bool {
    c.cfg["rcs"].as_bool().unwrap_or(false) && !c.c("messaging_service_sid").is_empty()
}

/// The person's number, without the `rcs:` Twilio puts on RCS messages,
/// so a person is one address whichever way their phone answered.
fn plain(addr: &str) -> String {
    addr.strip_prefix("rcs:").unwrap_or(addr).to_string()
}

/// A quick-reply content template with `n` buttons, all words as
/// variables: `{{1}}` the text, then title and id of each button.
pub fn quick_reply_template(n: usize) -> Value {
    let mut vars = serde_json::Map::new();
    vars.insert("1".into(), json!("Message"));
    let actions: Vec<Value> = (0..n)
        .map(|i| {
            let (t, id) = (2 + 2 * i, 3 + 2 * i);
            vars.insert(t.to_string(), json!(format!("Button {}", i + 1)));
            vars.insert(id.to_string(), json!(format!("b{}", i + 1)));
            json!({"title": format!("{{{{{t}}}}}"), "id": format!("{{{{{id}}}}}")})
        })
        .collect();
    json!({
        "friendly_name": format!("blastfurnace_quick_reply_{n}"),
        "language": "en",
        "variables": vars,
        "types": {"twilio/quick-reply": {"body": "{{1}}", "actions": actions}},
    })
}

/// The variables that fill [`quick_reply_template`] for one message.
pub fn quick_reply_vars(text: &str, buttons: &[(String, String)]) -> Value {
    let mut v = serde_json::Map::new();
    v.insert("1".into(), json!(text));
    for (i, (label, data)) in buttons.iter().enumerate() {
        // RCS cuts a suggestion's title at 25 characters.
        v.insert(
            (2 + 2 * i).to_string(),
            json!(label.chars().take(25).collect::<String>()),
        );
        v.insert((3 + 2 * i).to_string(), json!(data));
    }
    Value::Object(v)
}

/// The most cards in a carousel this server sends.
pub const MAX_CAROUSEL: usize = 10;

fn https(u: &str) -> bool {
    u.starts_with("https://") && u.len() > 8 && u.len() <= 2048 && !u.contains(char::is_whitespace)
}

/// One action from an app, `{type: reply | url | phone, title, value}`,
/// as Twilio's (`QUICK_REPLY`, `URL`, `PHONE_NUMBER`); `reply_max` is the
/// longest reply title (20 on a card, 25 in a carousel).
fn action(a: &Value, reply_max: usize) -> Result<(Value, &'static str, String)> {
    let title = a["title"].as_str().unwrap_or("").trim();
    let value = a["value"].as_str().unwrap_or("").trim();
    let kind = a["type"].as_str().unwrap_or("reply");
    let max = if kind == "reply" { reply_max } else { 25 };
    ensure!(
        !title.is_empty() && title.chars().count() <= max,
        "invalid: an action's title is 1 to {max} characters"
    );
    Ok(match kind {
        "reply" => {
            let id = if value.is_empty() { title } else { value };
            ensure!(
                id.len() <= 200,
                "invalid: a reply's value is at most 200 characters"
            );
            (
                json!({"type": "QUICK_REPLY", "title": title, "id": id}),
                "reply",
                String::new(),
            )
        }
        "url" => {
            ensure!(
                https(value),
                "invalid: a url action's value is an https:// address"
            );
            (
                json!({"type": "URL", "title": title, "url": value}),
                "url",
                format!("{title}: {value}"),
            )
        }
        "phone" => {
            ensure!(
                value.strip_prefix('+').is_some_and(
                    |d| (8..=15).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit())
                ),
                "invalid: a phone action's value is a number in E.164"
            );
            (
                json!({"type": "PHONE_NUMBER", "title": title, "phone": value}),
                "phone",
                format!("{title}: {value}"),
            )
        }
        _ => bail!("invalid: an action's type is reply, url or phone"),
    })
}

/// The content `types` for an RCS rich card or carousel, with a
/// `twilio/text` fallback (the text, then each link and number) for
/// phones without RCS. Checks Twilio's limits.
pub fn rich_content(text: &str, card: Option<&Value>, cards: Option<&[Value]>) -> Result<Value> {
    let mut extra: Vec<String> = vec![];
    let main = match (card, cards) {
        (Some(_), Some(_)) => bail!("invalid: give card or cards, not both"),
        (Some(c), None) => {
            let title = c["title"].as_str().unwrap_or("").trim();
            let body = c["body"].as_str().map(str::trim).unwrap_or(text);
            ensure!(
                title.chars().count() <= 200,
                "invalid: a card's title is at most 200 characters"
            );
            ensure!(
                body.chars().count() <= 1600,
                "invalid: a card's body is at most 1600 characters"
            );
            ensure!(
                !title.is_empty() || !body.is_empty(),
                "invalid: a card needs a title or a body"
            );
            let acts = c["actions"].as_array().cloned().unwrap_or_default();
            ensure!(acts.len() <= 4, "invalid: a card has at most 4 actions");
            let mut v = json!({});
            if !title.is_empty() {
                v["title"] = json!(title);
            }
            if !body.is_empty() {
                v["body"] = json!(body);
            }
            if let Some(m) = c["media"].as_str() {
                ensure!(https(m), "invalid: a card's media is an https:// address");
                v["media"] = json!([m]);
            }
            let mut out = vec![];
            for a in &acts {
                let (j, _, line) = action(a, 20)?;
                out.push(j);
                extra.extend(Some(line).filter(|l| !l.is_empty()));
            }
            if !out.is_empty() {
                v["actions"] = json!(out);
            }
            json!({"twilio/card": v})
        }
        (None, Some(cs)) => {
            ensure!(
                (2..=MAX_CAROUSEL).contains(&cs.len()),
                "invalid: a carousel has 2 to {MAX_CAROUSEL} cards"
            );
            let mut order: Option<Vec<&str>> = None;
            let mut out = vec![];
            for c in cs {
                let title = c["title"].as_str().unwrap_or("").trim();
                let body = c["body"].as_str().unwrap_or("").trim();
                ensure!(!body.is_empty(), "invalid: each carousel card has a body");
                ensure!(
                    title.chars().count() + body.chars().count() <= 160,
                    "invalid: a carousel card's title and body are at most 160 characters together"
                );
                let media = c["media"].as_str().unwrap_or("");
                ensure!(
                    https(media),
                    "invalid: each carousel card has media, an https:// image or video"
                );
                let acts = c["actions"].as_array().cloned().unwrap_or_default();
                ensure!(
                    (1..=2).contains(&acts.len()),
                    "invalid: each carousel card has 1 or 2 actions"
                );
                let mut kinds = vec![];
                let mut js = vec![];
                for a in &acts {
                    let (j, k, line) = action(a, 25)?;
                    kinds.push(k);
                    js.push(j);
                    extra.extend(Some(line).filter(|l| !l.is_empty()));
                }
                match &order {
                    None => order = Some(kinds),
                    Some(o) => ensure!(
                        *o == kinds,
                        "invalid: every carousel card has the same kinds of action, in the same order"
                    ),
                }
                let mut v = json!({"body": body, "media": media, "actions": js});
                if !title.is_empty() {
                    v["title"] = json!(title);
                }
                out.push(v);
            }
            json!({"twilio/carousel": {"body": text, "cards": out}})
        }
        (None, None) => bail!("invalid: no card"),
    };
    let mut fallback = text.to_string();
    for l in extra {
        fallback.push('\n');
        fallback.push_str(&l);
    }
    let mut types = main;
    types["twilio/text"] = json!({"body": fallback.chars().take(1600).collect::<String>()});
    Ok(types)
}

pub struct Twilio(pub Conf);

/// Content template ids made on this server, by number of buttons.
static TEMPLATES: std::sync::Mutex<Vec<(String, usize, String)>> =
    std::sync::Mutex::new(Vec::new());

/// Twilio's signature for a POST to `url` with form `params`.
pub fn signature(auth_token: &str, url: &str, params: &[(String, String)]) -> String {
    use hmac::{Hmac, Mac};
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort();
    let mut data = url.to_string();
    for (k, v) in sorted {
        data.push_str(k);
        data.push_str(v);
    }
    let mut m =
        Hmac::<sha1::Sha1>::new_from_slice(auth_token.as_bytes()).expect("hmac takes any key");
    m.update(data.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

fn form(body: &[u8]) -> Vec<(String, String)> {
    serde_urlencoded::from_bytes(body).unwrap_or_default()
}

/// A message or a status callback, from a webhook's form.
pub fn map(params: &[(String, String)]) -> (Option<InMsg>, Option<StatusUpdate>) {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let sid = get("MessageSid")
        .or(get("SmsSid"))
        .unwrap_or("")
        .to_string();
    if let (Some(st), None) = (get("MessageStatus"), get("Body")) {
        let status = match st {
            "sent" => "sent",
            "delivered" => "delivered",
            "read" => "read",
            "undelivered" | "failed" => "failed",
            _ => return (None, None),
        };
        let reason = get("ErrorCode").map(|c| format!("Twilio error {c}"));
        return (
            None,
            Some(StatusUpdate {
                platform_id: sid,
                status,
                reason,
            }),
        );
    }
    let from = plain(get("From").unwrap_or(""));
    if from.is_empty() {
        return (None, None);
    }
    // A tapped RCS suggestion: its id is the button's data.
    let button = get("ButtonPayload")
        .filter(|b| !b.is_empty())
        .map(str::to_string);
    (
        Some(InMsg {
            user: from.clone(),
            address: from,
            name: String::new(),
            text: get("Body")
                .filter(|b| !b.is_empty())
                .or(get("ButtonText"))
                .unwrap_or("")
                .to_string(),
            reply_to: None,
            button,
            id: sid,
            reply_token: None,
        }),
        None,
    )
}

/// Rich content templates made on this server: (account, hash, sid).
static RICH: std::sync::Mutex<Vec<(String, String, String)>> = std::sync::Mutex::new(Vec::new());

impl Twilio {
    fn content_base(&self) -> &str {
        if self.0.base == BASE {
            CONTENT_BASE
        } else {
            self.0.base.as_str()
        }
    }

    /// A content template for rich `types`, made once per account and
    /// content (the most recent 500 are remembered).
    async fn rich_template(&self, types: &Value) -> Result<String> {
        use sha2::Digest;
        let account = self.0.c("account_sid").to_string();
        let hash = hex::encode(sha2::Sha256::digest(types.to_string().as_bytes()));
        if let Some((_, _, sid)) = RICH
            .lock()
            .unwrap()
            .iter()
            .find(|(a, h, _)| *a == account && *h == hash)
        {
            return Ok(sid.clone());
        }
        let body = json!({"friendly_name": format!("blastfurnace_rich_{}", &hash[..16]),
            "language": "en", "types": types});
        let v = self
            .0
            .send(
                self.0
                    .h
                    .post(format!("{}/v1/Content", self.content_base()))
                    .basic_auth(&account, Some(self.0.s("auth_token")))
                    .json(&body),
            )
            .await?;
        let sid = v["sid"]
            .as_str()
            .context("Twilio made no content template")?
            .to_string();
        let mut m = RICH.lock().unwrap();
        m.push((account, hash, sid.clone()));
        let extra = m.len().saturating_sub(500);
        m.drain(..extra);
        Ok(sid)
    }

    /// The quick-reply template for `n` buttons, made once per account.
    async fn template(&self, n: usize) -> Result<String> {
        let account = self.0.c("account_sid").to_string();
        if let Some((_, _, sid)) = TEMPLATES
            .lock()
            .unwrap()
            .iter()
            .find(|(a, k, _)| *a == account && *k == n)
        {
            return Ok(sid.clone());
        }
        let base = self.content_base();
        let v = self
            .0
            .send(
                self.0
                    .h
                    .post(format!("{base}/v1/Content"))
                    .basic_auth(&account, Some(self.0.s("auth_token")))
                    .json(&quick_reply_template(n)),
            )
            .await?;
        let sid = v["sid"]
            .as_str()
            .context("Twilio made no content template")?
            .to_string();
        TEMPLATES.lock().unwrap().push((account, n, sid.clone()));
        Ok(sid)
    }
}

impl ChannelAdapter for Twilio {
    fn kind(&self) -> Kind {
        Kind::Sms
    }

    fn caps(&self) -> Caps {
        Caps {
            inbound: "webhook",
            verified_by: "X-Twilio-Signature (HMAC-SHA1, auth token)",
            threaded_replies: false,
            buttons: rcs(&self.0),
            receipts: if rcs(&self.0) {
                &["delivered", "read"]
            } else {
                &["delivered"]
            },
            max_len: 1600,
            window_hours: None,
        }
    }

    fn verify(&self, h: &Hook) -> Result<()> {
        let token = self.0.s("auth_token");
        ensure!(!token.is_empty(), "no auth token");
        let want = signature(token, &h.url, &form(&h.body));
        let got = h.header("x-twilio-signature").unwrap_or("");
        ensure!(
            same(want.as_bytes(), got.as_bytes()),
            "the signature doesn't match"
        );
        Ok(())
    }

    fn receive(&self, h: &Hook) -> Result<Received> {
        let (m, s) = map(&form(&h.body));
        Ok(Received {
            messages: m.into_iter().collect(),
            statuses: s.into_iter().collect(),
            ..Default::default()
        })
    }

    fn respond(&self, _r: &Received, _answers: &[String]) -> Resp {
        // An empty TwiML answer: replies go out through the API, with receipts.
        Resp {
            status: 200,
            content_type: "text/xml",
            body: r#"<?xml version="1.0" encoding="UTF-8"?><Response></Response>"#.into(),
        }
    }

    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent> {
        Box::pin(async move {
            let sid = self.0.c("account_sid");
            let to = plain(&m.address);
            let buttons = &m.buttons[..m.buttons.len().min(MAX_RCS_BUTTONS)];
            let content = if let Some(types) = m.rich.as_ref().filter(|_| rcs(&self.0)) {
                Some((self.rich_template(types).await?, String::new()))
            } else if rcs(&self.0) && !buttons.is_empty() {
                Some((
                    self.template(buttons.len()).await?,
                    quick_reply_vars(&m.text, buttons).to_string(),
                ))
            } else {
                None
            };
            let mut f: Vec<(&str, &str)> = vec![("To", &to)];
            match &content {
                // Phones without RCS get the words, from the template's text.
                Some((csid, vars)) => {
                    f.push(("ContentSid", csid));
                    if !vars.is_empty() {
                        f.push(("ContentVariables", vars));
                    }
                }
                None => f.push(("Body", &m.text)),
            }
            match self.0.c("messaging_service_sid") {
                "" => f.push(("From", m.from.as_deref().unwrap_or(self.0.c("from")))),
                ms => {
                    f.push(("MessagingServiceSid", ms));
                    // A number in the service's pool, chosen by the app.
                    if let Some(n) = &m.from {
                        f.push(("From", n));
                    }
                }
            }
            if self.0.webhook_url.starts_with("https://") {
                f.push(("StatusCallback", &self.0.webhook_url));
            }
            let v = self
                .0
                .send(
                    self.0
                        .h
                        .post(format!(
                            "{}/2010-04-01/Accounts/{sid}/Messages.json",
                            self.0.base
                        ))
                        .basic_auth(sid, Some(self.0.s("auth_token")))
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(serde_urlencoded::to_string(&f)?),
                )
                .await?;
            Ok(Sent {
                platform_id: v["sid"].as_str().unwrap_or("").to_string(),
                address: None,
            })
        })
    }

    fn setup<'a>(&'a self) -> Fut<'a, Value> {
        Box::pin(async move {
            ensure!(
                !self.0.c("from").is_empty() || !self.0.c("messaging_service_sid").is_empty(),
                "invalid: SMS needs from (a Twilio number) or messaging_service_sid"
            );
            let sid = self.0.c("account_sid");
            self.0
                .send(
                    self.0
                        .h
                        .get(format!("{}/2010-04-01/Accounts/{sid}.json", self.0.base))
                        .basic_auth(sid, Some(self.0.s("auth_token"))),
                )
                .await?;
            Ok(json!({}))
        })
    }

    fn how_to_link(&self, code: &str) -> String {
        match self.0.c("from") {
            "" => format!("Text {code} to the server's number."),
            n => format!("Text {code} to {n}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn signs_like_twilio() {
        // The parameters of Twilio's example (webhooks-security); the value
        // computed independently with Python's hmac and hashlib.sha1.
        let params = p(&[
            ("CallSid", "CA1234567890ABCDE"),
            ("Caller", "+12349013030"),
            ("Digits", "1234"),
            ("From", "+12349013030"),
            ("To", "+18005551212"),
        ]);
        assert_eq!(
            signature(
                "12345",
                "https://mycompany.com/myapp.php?foo=1&bar=2",
                &params
            ),
            "0/KCTR6DLpKmkAf8muzZqo1nDgQ="
        );
        let t = Twilio(Conf::new(
            Kind::Sms,
            json!({}),
            json!({"auth_token": "12345"}),
            BASE,
            "",
        ));
        let body = serde_urlencoded::to_string(&params).unwrap();
        let mut h = Hook {
            url: "https://mycompany.com/myapp.php?foo=1&bar=2".into(),
            body: body.into_bytes(),
            ..Default::default()
        };
        assert!(t.verify(&h).is_err());
        h.headers.insert(
            "x-twilio-signature".into(),
            "0/KCTR6DLpKmkAf8muzZqo1nDgQ=".into(),
        );
        assert!(t.verify(&h).is_ok());
        h.url = "https://mycompany.com/other".into();
        assert!(t.verify(&h).is_err());
    }

    #[test]
    fn rcs_buttons_and_taps() {
        let t = quick_reply_template(2);
        assert_eq!(
            t["types"]["twilio/quick-reply"]["actions"][1]["id"],
            "{{5}}"
        );
        assert_eq!(t["variables"]["4"], "Button 2");
        let v = quick_reply_vars(
            "Task due",
            &[
                ("Done".into(), "done:ob_1".into()),
                (
                    "A very long label that RCS cuts".into(),
                    "later:ob_1".into(),
                ),
            ],
        );
        assert_eq!(v["1"], "Task due");
        assert_eq!(v["3"], "done:ob_1");
        assert_eq!(v["4"].as_str().unwrap().chars().count(), 25);
        let (m, _) = map(&p(&[
            ("MessageSid", "SM9"),
            ("From", "rcs:+819012345678"),
            ("ButtonPayload", "done:ob_1"),
            ("ButtonText", "Done"),
        ]));
        let m = m.unwrap();
        assert_eq!(
            (m.address.as_str(), m.button.as_deref(), m.text.as_str()),
            ("+819012345678", Some("done:ob_1"), "Done")
        );
        // Off unless asked for, and only with a Messaging Service.
        let c = |cfg| Twilio(Conf::new(Kind::Sms, cfg, json!({}), BASE, ""));
        assert!(!c(json!({"rcs": true, "from": "+1555"})).caps().buttons);
        assert!(
            c(json!({"rcs": true, "messaging_service_sid": "MG1"}))
                .caps()
                .buttons
        );
    }

    #[test]
    fn rich_cards_and_carousels() {
        let t = rich_content(
            "Kiln 3 is over temperature",
            Some(
                &json!({"title": "Kiln 3", "media": "https://bf.example/k3.png", "actions": [
                {"type": "reply", "title": "On my way", "value": "ack:k3"},
                {"type": "url", "title": "Open the dashboard", "value": "https://bf.example/k3"},
                {"type": "phone", "title": "Call the floor", "value": "+81312345678"}]}),
            ),
            None,
        )
        .unwrap();
        let c = &t["twilio/card"];
        assert_eq!(c["title"], "Kiln 3");
        assert_eq!(c["body"], "Kiln 3 is over temperature");
        assert_eq!(c["media"], json!(["https://bf.example/k3.png"]));
        assert_eq!(
            c["actions"][0],
            json!({"type": "QUICK_REPLY", "title": "On my way", "id": "ack:k3"})
        );
        assert_eq!(c["actions"][1]["url"], "https://bf.example/k3");
        assert_eq!(c["actions"][2]["phone"], "+81312345678");
        assert_eq!(
            t["twilio/text"]["body"],
            "Kiln 3 is over temperature\nOpen the dashboard: https://bf.example/k3\nCall the floor: +81312345678"
        );
        // Limits are refused, not cut.
        let bad = |card: Value| rich_content("x", Some(&card), None).is_err();
        assert!(bad(json!({"media": "http://bf.example/a.png"})));
        assert!(bad(
            json!({"actions": [{"type": "url", "title": "Go", "value": "javascript:alert(1)"}]})
        ));
        assert!(bad(
            json!({"actions": [{"type": "reply", "title": "A reply title over twenty"}]})
        ));
        assert!(bad(
            json!({"actions": [{"type": "phone", "title": "Call", "value": "0312345678"}]})
        ));
        assert!(bad(
            json!({"actions": (0..5).map(|i| json!({"title": format!("r{i}")})).collect::<Vec<_>>()})
        ));
        let card = |n: &str| {
            json!({"title": n, "body": "Fired at 1250°C", "media": format!("https://bf.example/{n}.jpg"),
            "actions": [{"type": "reply", "title": "Pick", "value": format!("pick:{n}")}]})
        };
        let t = rich_content("Glazes", None, Some(&[card("celadon"), card("tenmoku")])).unwrap();
        assert_eq!(
            t["twilio/carousel"]["cards"][1]["media"],
            "https://bf.example/tenmoku.jpg"
        );
        assert_eq!(
            t["twilio/carousel"]["cards"][0]["actions"][0]["id"],
            "pick:celadon"
        );
        assert!(rich_content("x", None, Some(&[card("a")])).is_err());
        let mut odd = card("b");
        odd["actions"] = json!([{"type": "url", "title": "See", "value": "https://bf.example/b"}]);
        assert!(rich_content("x", None, Some(&[card("a"), odd])).is_err());
        assert!(rich_content("x", Some(&card("a")), Some(&[card("a"), card("b")])).is_err());
    }

    #[test]
    fn maps_messages_and_statuses() {
        let (m, s) = map(&p(&[
            ("MessageSid", "SM1"),
            ("From", "+819012345678"),
            ("To", "+15550001111"),
            ("Body", "done"),
        ]));
        let m = m.unwrap();
        assert!(s.is_none());
        assert_eq!(
            (m.user.as_str(), m.text.as_str(), m.id.as_str()),
            ("+819012345678", "done", "SM1")
        );
        let (m, s) = map(&p(&[
            ("MessageSid", "SM2"),
            ("MessageStatus", "undelivered"),
            ("ErrorCode", "30003"),
        ]));
        assert!(m.is_none());
        let s = s.unwrap();
        assert_eq!(s.status, "failed");
        assert_eq!(s.reason.as_deref(), Some("Twilio error 30003"));
        let (_, s) = map(&p(&[("MessageSid", "SM2"), ("MessageStatus", "delivered")]));
        assert_eq!(s.unwrap().status, "delivered");
    }
}
