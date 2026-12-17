// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: project mail. A stand-in relay takes what the server sends;
//! raw RFC 5322 messages, made here, come in through the inbound webhook.

use super::tests::{client, ok, start_server, tiny_server, Handler};
use super::*;
use hmac::Mac;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const PASS: &str = "mx.example.com; spf=pass smtp.mailfrom=example.net; dkim=pass header.d=example.net header.s=s1; dmarc=pass header.from=example.net";
const FAIL: &str = "mx.example.com; spf=fail smtp.mailfrom=example.net; dkim=fail header.d=example.net; dmarc=fail header.from=example.net";

struct Mail {
    url: String,
    secret: String,
    http: reqwest::blocking::Client,
}

impl Mail {
    fn post(&self, body: &[u8], secret: &str, content_type: &str) -> (u16, Value) {
        let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(body);
        let r = self
            .http
            .post(format!("{}/v1/mail/inbound", self.url))
            .header("content-type", content_type)
            .header(
                "x-blastfurnace-signature",
                format!("sha256={}", hex::encode(m.finalize().into_bytes())),
            )
            .body(body.to_vec())
            .send()
            .unwrap();
        let code = r.status().as_u16();
        (code, r.json().unwrap_or(Value::Null))
    }

    fn send(&self, raw: &str) -> Value {
        let (code, v) = self.post(raw.as_bytes(), &self.secret, "message/rfc822");
        assert_eq!(code, 200, "{v}");
        v
    }
}

/// A plain-text message, made the way a relay would hand it over.
fn mime(
    from: &str,
    to: &str,
    subject: &str,
    id: &str,
    extra: &str,
    auth: &str,
    body: &str,
) -> String {
    format!(
        "Authentication-Results: {auth}\r\nFrom: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\nDate: Fri, 18 Dec 2026 09:00:00 +0000\r\nMIME-Version: 1.0\r\n{extra}Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
}

fn find_post(c: &Client, space: &str, id: &str) -> Value {
    for _ in 0..40 {
        ok(c, json!({"action": "sync"}));
        let feed = ok(c, json!({"action": "feed", "space": space}));
        if let Some(p) = feed.as_array().unwrap().iter().find(|p| p["id"] == id) {
            let mut p = p.clone();
            p["body"] = ok(c, json!({"action": "tree", "post": id}))["body"].clone();
            return p;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("no post {id}");
}

fn find_comment(c: &Client, post: &str, id: &str) -> Value {
    for _ in 0..40 {
        ok(c, json!({"action": "sync"}));
        let tree = ok(c, json!({"action": "tree", "post": post}));
        if let Some(x) = tree["comments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
        {
            return x.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("no comment {id} on {post}");
}

fn field(v: &Value, label: &str) -> String {
    v["card"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["label"] == label)
        .map(|f| f["value"].as_str().unwrap().to_string())
        .unwrap_or_default()
}

fn wait_sent(sent: &Arc<Mutex<Vec<Value>>>, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..80 {
        if let Some(v) = sent.lock().unwrap().iter().rev().find(|v| f(v)) {
            return v.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("nothing sent: {what}; sent {:?}", sent.lock().unwrap());
}

/// The address after `label` in a mail's text.
fn after(text: &str, label: &str) -> String {
    let i = text
        .find(label)
        .unwrap_or_else(|| panic!("no {label} in {text}"))
        + label.len();
    text[i..].split_whitespace().next().unwrap().to_string()
}

#[test]
fn project_mail_end_to_end() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Kiln Rebuild", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    // The relay: it takes what the server sends.
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let s2 = sent.clone();
    let handler: Arc<Handler> = Arc::new(move |_m, _p, _h, body| {
        s2.lock()
            .unwrap()
            .push(serde_json::from_slice(body).unwrap_or_default());
        (200, vec![], "{}".into())
    });
    let relay = tiny_server(handler);

    // Nothing comes in before mail is set up.
    let http = reqwest::blocking::Client::new();
    let r = http
        .post(format!("{url}/v1/mail/inbound"))
        .body("From: a@example.net\r\n\r\nhi")
        .send()
        .unwrap();
    assert_eq!(r.status(), 404);

    let chan = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "email", "send_url": format!("{relay}/send"), "from": "furnace@mail.example.com"}),
    );
    let secret = chan["show_once"]["inbound_secret"]
        .as_str()
        .unwrap()
        .to_string();
    // Only server admins set up mail.
    let e: Value =
        serde_json::from_str(&ken.call_json(
            &json!({"action": "mail_settings", "domain": "mail.example.com"}).to_string(),
        ))
        .unwrap();
    assert_eq!(e["ok"], false);
    let st = ok(
        &aiko,
        json!({"action": "mail_settings", "domain": "mail.example.com", "authserv_id": "mx.example.com"}),
    );
    assert_eq!(st["domain"], "mail.example.com");
    assert_eq!(st["outbound"]["ready"], true);
    assert_eq!(st["inbound_secret_set"], true);
    assert!(st["inbound_url"]
        .as_str()
        .unwrap()
        .ends_with("/v1/mail/inbound"));

    // A space needs @furnace before its address works.
    let e: Value = serde_json::from_str(&aiko.call_json(
        &json!({"action": "space_mail_set", "space": space, "enabled": true}).to_string(),
    ))
    .unwrap();
    assert!(e["error"].as_str().unwrap().contains("furnace"), "{e}");
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    let sm = ok(
        &aiko,
        json!({"action": "space_mail_set", "space": space, "enabled": true, "alias": "kiln"}),
    );
    let addr = sm["address"].as_str().unwrap().to_string();
    assert!(
        addr.starts_with("kiln-rebuild+") && addr.ends_with("@mail.example.com"),
        "{sm}"
    );
    assert_eq!(sm["alias_address"], "kiln@mail.example.com");
    assert_eq!(sm["guests"], "off");
    let task_addr = sm["task_address"].as_str().unwrap().to_string();
    // Members read it; only space admins change it.
    assert_eq!(
        ok(&ken, json!({"action": "space_mail", "space": space}))["address"],
        addr
    );
    let e: Value = serde_json::from_str(&ken.call_json(
        &json!({"action": "space_mail_set", "space": space, "guests": "guest"}).to_string(),
    ))
    .unwrap();
    assert_eq!(e["ok"], false);

    // Ken proves his address on the email channel (Tuyeres), with a code.
    let code = ok(
        &ken,
        json!({"action": "channel_link_code", "kind": "email"}),
    )["code"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = chan["webhook_url"].as_str().unwrap();
    let hook = format!("{url}{}", &hook[hook.find("/v1/").unwrap()..]);
    let link =
        json!({"from": "Ken <ken@example.net>", "text": code, "message_id": "<link@example.net>"})
            .to_string();
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(link.as_bytes());
    let r = http
        .post(&hook)
        .header("content-type", "application/json")
        .header(
            "x-blastfurnace-signature",
            format!("sha256={}", hex::encode(m.finalize().into_bytes())),
        )
        .body(link)
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        ok(&ken, json!({"action": "channel_identities"}))["identities"][0]["external"],
        "ken@example.net"
    );

    let mail = Mail {
        url: url.clone(),
        secret: secret.clone(),
        http: http.clone(),
    };

    // A bad signature is refused.
    let raw = mime(
        "Ken <ken@example.net>",
        &addr,
        "Hello",
        "m0@example.net",
        "",
        PASS,
        "hi",
    );
    assert_eq!(
        mail.post(raw.as_bytes(), "not-the-secret", "message/rfc822")
            .0,
        401
    );

    // New mail from a member is a post, with a card that says where it came from.
    let raw = mime(
        "Ken <ken@example.net>",
        &addr,
        "Burner quotes",
        "m1@example.net",
        "",
        PASS,
        "Two quotes came in.\r\nThe cheaper one is fine.",
    );
    let r = mail.send(&raw);
    assert_eq!(
        (r["accepted"].as_bool(), r["action"].as_str()),
        (Some(true), Some("post")),
        "{r}"
    );
    assert_eq!(r["sender"], "member");
    let post = r["post"].as_str().unwrap().to_string();
    let p = find_post(&aiko, &space, &post);
    assert_eq!(p["title"], "Burner quotes");
    assert!(p["body"]
        .as_str()
        .unwrap()
        .contains("The cheaper one is fine."));
    assert_eq!(p["card"]["kind"], "email");
    assert_eq!(field(&p, "Source"), "Email");
    assert_eq!(field(&p, "From"), "@ken");
    assert_eq!(field(&p, "Sender"), "member");
    assert_eq!(field(&p, "DKIM"), "pass (example.net)");
    assert_eq!(field(&p, "DMARC"), "pass");
    // The same message again (a relay retrying) is taken once.
    assert_eq!(mail.send(&raw)["duplicate"], true);

    // A reply (by In-Reply-To) is a comment on it; the quoted part is left out.
    let reply = mime(
        "Ken <ken@example.net>",
        &addr,
        "Re: Burner quotes",
        "m2@example.net",
        "In-Reply-To: <m1@example.net>\r\nReferences: <m1@example.net>\r\n",
        PASS,
        "Ordered it.\r\n\r\nOn Fri, Ken wrote:\r\n> Two quotes came in.",
    );
    let r = mail.send(&reply);
    assert_eq!(r["action"], "comment", "{r}");
    assert_eq!(r["post"], post.as_str());
    let c = find_comment(&aiko, &post, r["comment"].as_str().unwrap());
    assert_eq!(c["body"], "Ordered it.");
    assert_eq!(c["card"]["kind"], "email");

    // "task:" in the subject, or the +task address, makes a task.
    let r = mail.send(&mime(
        "Ken <ken@example.net>",
        &addr,
        "task: Book the crane",
        "m3@example.net",
        "",
        PASS,
        "Next week.",
    ));
    assert_eq!(r["action"], "task", "{r}");
    let p = find_post(&aiko, &space, r["post"].as_str().unwrap());
    assert_eq!(p["title"], "Book the crane");
    let r = mail.send(&mime(
        "Ken <ken@example.net>",
        &task_addr,
        "Order firebrick",
        "m4@example.net",
        "",
        PASS,
        "300 of them.",
    ));
    assert_eq!(r["action"], "task", "{r}");
    find_post(&aiko, &space, r["post"].as_str().unwrap());
    let tasks = ok(&aiko, json!({"action": "tasks", "space": space}));
    let titles: Vec<&str> = tasks
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Book the crane") && titles.contains(&"Order firebrick"),
        "{tasks}"
    );
    // The alias works too.
    let r = mail.send(&mime(
        "Ken <ken@example.net>",
        "kiln@mail.example.com",
        "Via alias",
        "m5@example.net",
        "",
        PASS,
        "ok",
    ));
    assert_eq!(r["action"], "post", "{r}");

    // Someone who isn't a member is refused by default, with a bounce note.
    let stranger = mime(
        "Mia <mia@example.org>",
        &addr,
        "Can I help?",
        "s1@example.org",
        "",
        "mx.example.com; dkim=pass header.d=example.org; dmarc=pass",
        "Hello",
    );
    let r = mail.send(&stranger);
    assert_eq!(r["accepted"], false);
    assert_eq!(r["reason"], "not_a_member");
    assert!(
        r["bounce"].as_str().unwrap().contains("Only members"),
        "{r}"
    );
    // So is a member whose mail fails DKIM and DMARC: it isn't matched to Ken.
    let forged = mime(
        "Ken <ken@example.net>",
        &addr,
        "Wire the money",
        "f1@example.net",
        "",
        FAIL,
        "Urgent",
    );
    assert_eq!(mail.send(&forged)["reason"], "not_a_member");
    // A message without a matching address, and junk, are refused too.
    assert_eq!(
        mail.send(&mime(
            "Ken <ken@example.net>",
            "nobody@mail.example.com",
            "x",
            "n1@example.net",
            "",
            PASS,
            "x"
        ))["reason"],
        "no_such_address"
    );
    let (code, v) = mail.post(b"\x00\x01not mail at all", &secret, "message/rfc822");
    assert_eq!(code, 400, "{v}");
    assert_eq!(v["reason"], "malformed");
    let (code, _) = mail.post(b"Subject: no sender\r\n\r\nhi", &secret, "message/rfc822");
    assert_eq!(code, 400);
    // Auto-replies are dropped without a bounce.
    let auto = mime(
        "Ken <ken@example.net>",
        &addr,
        "Out of office",
        "a1@example.net",
        "Auto-Submitted: auto-replied\r\n",
        PASS,
        "Away",
    );
    let r = mail.send(&auto);
    assert_eq!(
        (r["reason"].as_str(), r["bounce"].is_null()),
        (Some("auto_submitted"), true)
    );

    // Too big is refused.
    ok(
        &aiko,
        json!({"action": "mail_settings", "max_bytes": 16384}),
    );
    let big = mime(
        "Ken <ken@example.net>",
        &addr,
        "Big",
        "b1@example.net",
        "",
        PASS,
        &"x".repeat(20_000),
    );
    let (code, v) = mail.post(big.as_bytes(), &secret, "message/rfc822");
    assert_eq!(code, 413);
    assert!(v["bounce"].as_str().unwrap().contains("larger"), "{v}");
    ok(
        &aiko,
        json!({"action": "mail_settings", "max_bytes": 10485760}),
    );

    // Guests, when the space allows them: the stranger's mail is a post,
    // and the forged one is a guest's, not Ken's.
    ok(
        &aiko,
        json!({"action": "space_mail_set", "space": space, "guests": "guest"}),
    );
    let r = mail.send(&stranger);
    assert_eq!(
        (r["action"].as_str(), r["sender"].as_str()),
        (Some("post"), Some("guest")),
        "{r}"
    );
    let guest_post = r["post"].as_str().unwrap().to_string();
    let p = find_post(&aiko, &space, &guest_post);
    assert_eq!(field(&p, "From"), "Mia <mia@example.org>");
    assert_eq!(field(&p, "Sender"), "guest");
    let r = mail.send(&forged);
    assert_eq!(r["sender"], "guest", "{r}");
    let p = find_post(&aiko, &space, r["post"].as_str().unwrap());
    assert_eq!(field(&p, "From"), "Ken <ken@example.net>");
    assert_eq!(field(&p, "DKIM"), "fail");
    assert_eq!(field(&p, "DMARC"), "fail");

    // HTML-only mail is turned into text, scripts and styles left out.
    let html = format!(
        "Authentication-Results: {PASS}\r\nFrom: Ken <ken@example.net>\r\nTo: {addr}\r\nSubject: Floor plan\r\nMessage-ID: <h1@example.net>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><head><style>p {{color: red}}</style></head><body><p>The <b>east wall</b> moves.</p><script>steal()</script><img src=\"https://tracker.example.org/p.gif\"></body></html>\r\n"
    );
    let r = mail.send(&html);
    let p = find_post(&aiko, &space, r["post"].as_str().unwrap());
    let body = p["body"].as_str().unwrap();
    assert!(
        body.contains("east wall") && body.contains("moves"),
        "{body}"
    );
    assert!(
        !body.contains("steal") && !body.contains("color") && !body.contains("<"),
        "{body}"
    );
    assert_eq!(field(&p, "Format"), "converted from HTML");

    // An attachment becomes a file on the post.
    let multi = format!(
        "Authentication-Results: {PASS}\r\nFrom: Ken <ken@example.net>\r\nTo: {addr}\r\nSubject: Drawings\r\nMessage-ID: <att1@example.net>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSee the notes.\r\n--b1\r\nContent-Type: text/plain; name=\"notes.txt\"\r\nContent-Disposition: attachment; filename=\"notes.txt\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--b1--\r\n",
        {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode("Firebrick: 300\nMortar: 12 bags\n")
        }
    );
    let r = mail.send(&multi);
    assert_eq!(r["attachments"], 1, "{r}");
    let att_post = r["post"].as_str().unwrap().to_string();
    find_post(&aiko, &space, &att_post);
    let tree = ok(&aiko, json!({"action": "tree", "post": att_post}));
    let att = tree["attachments"].as_array().unwrap();
    assert_eq!(att.len(), 1, "{tree}");
    assert_eq!(att[0]["file"]["name"], "notes.txt");
    let text = ok(
        &aiko,
        json!({"action": "file_download", "file": att[0]["file"]["id"], "text": true}),
    );
    assert!(text.to_string().contains("Mortar: 12 bags"), "{text}");

    // The firewall: a secret in a message is refused.
    ok(&aiko, json!({"action": "set_firewall", "mode": "block"}));
    let leak = format!(
        "the deploy key is ghp_{}",
        "q7Rk2LmX9vTz4NwB8cYd1HsJ6pFa3UeG5iKo"
    );
    let r = mail.send(&mime(
        "Ken <ken@example.net>",
        &addr,
        "Keys",
        "k1@example.net",
        "",
        PASS,
        &leak,
    ));
    assert_eq!(r["reason"], "secret", "{r}");
    assert!(r["bounce"].as_str().unwrap().starts_with("Not posted"));
    ok(&aiko, json!({"action": "set_firewall", "mode": "warn"}));

    // Stakeholders: Ann follows the space by email.
    let e: Value = serde_json::from_str(
        &ken.call_json(
            &json!({"action": "stakeholder_add", "space": space, "email": "ann@example.net"})
                .to_string(),
        ),
    )
    .unwrap();
    assert_eq!(e["ok"], false, "only space admins add stakeholders");
    let sh = ok(
        &aiko,
        json!({"action": "stakeholder_add", "space": space, "email": "Ann@Example.net", "name": "Ann Lee"}),
    );
    assert_eq!(sh["email"], "ann@example.net");
    assert_eq!(
        ok(&ken, json!({"action": "stakeholders", "space": space}))
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Her digest covers what happened since she was added.
    let news = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Kiln lighting date", "body": "We light it on the 4th."}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    // (The daily pass may already have sent it, once past the digest hour.)
    let queued = ok(
        &aiko,
        json!({"action": "stakeholder_digest", "space": space}),
    )["queued"]
        .as_i64()
        .unwrap();
    assert!(queued <= 1);
    let digest = wait_sent(&sent, "the digest", |v| {
        v["to"] == "ann@example.net" && v["subject"].as_str().unwrap_or("").contains("digest")
    });
    let text = digest["text"].as_str().unwrap();
    assert!(text.contains("Kiln lighting date"), "{text}");
    assert!(!text.contains("Burner quotes"), "older than Ann: {text}");
    assert_eq!(digest["reply_to"], addr.as_str());
    assert!(digest["from"]
        .as_str()
        .unwrap()
        .contains("furnace@mail.example.com"));
    let reply_to = after(text, "Reply about this: ");
    assert!(reply_to.contains("+r_"), "{reply_to}");

    // Her reply lands as a comment, even from a domain without DMARC (the
    // reply address was made for her).
    let r = mail.send(&mime(
        "Ann Lee <ann@example.net>",
        &reply_to,
        "Re: Kiln lighting date",
        "ann1@example.net",
        "",
        "mx.example.com; spf=pass smtp.mailfrom=example.net; dkim=none; dmarc=none",
        "Can we make it the 5th?",
    ));
    assert_eq!(
        (r["action"].as_str(), r["sender"].as_str()),
        (Some("comment"), Some("stakeholder")),
        "{r}"
    );
    assert_eq!(r["post"], news.as_str());
    let c = find_comment(&aiko, &news, r["comment"].as_str().unwrap());
    assert_eq!(field(&c, "From"), "Ann Lee <ann@example.net>");
    assert_eq!(field(&c, "Sender"), "stakeholder");
    // The reply address is hers alone.
    let r = mail.send(&mime(
        "Mia <mia@example.org>",
        &reply_to,
        "Re: x",
        "mia2@example.org",
        "",
        PASS,
        "me too",
    ));
    assert_eq!(r["reason"], "bad_reply_address", "{r}");

    // Aiko answers in the app; Ann gets it by email, with a reply address.
    let answered = ok(
        &aiko,
        json!({"action": "comment", "post": news, "body": "The 5th works."}),
    );
    let _ = answered;
    ok(&aiko, json!({"action": "sync"}));
    let note = wait_sent(&sent, "the notification", |v| {
        v["to"] == "ann@example.net" && v["text"].as_str().unwrap_or("").contains("The 5th works.")
    });
    assert_eq!(note["subject"], "Re: Kiln lighting date");
    assert!(note["reply_to"].as_str().unwrap().contains("+r_"));
    assert!(
        note["headers"]["In-Reply-To"]
            .as_str()
            .unwrap()
            .contains("ann1@example.net")
            || note["headers"]["In-Reply-To"].is_null()
    );

    // An approval by link: opening it changes nothing; the button answers.
    let e: Value = serde_json::from_str(&ken.call_json(
        &json!({"action": "email_approval", "post": news, "approval": "deploy"}).to_string(),
    ))
    .unwrap();
    assert_eq!(e["ok"], false, "members don't ask for approvals");
    let req = ok(
        &aiko,
        json!({"action": "email_approval", "post": news, "approval": "deploy", "summary": "Light the kiln on the 5th"}),
    );
    assert_eq!(
        (req["native"].as_bool(), req["to"][0].as_str()),
        (Some(false), Some("ann@example.net")),
        "{req}"
    );
    let ask = wait_sent(&sent, "the approval request", |v| {
        v["to"] == "ann@example.net"
            && v["subject"]
                .as_str()
                .unwrap_or("")
                .starts_with("Approval asked: deploy")
    });
    let text = ask["text"].as_str().unwrap();
    let link = after(text, "Approve: ");
    assert!(link.starts_with("http://127.0.0.1/v1/mail/act/"), "{link}");
    let path = &link[link.find("/v1/").unwrap()..];
    let page = http.get(format!("{url}{path}")).send().unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("default-src 'none'"));
    assert!(page.text().unwrap().contains("Light the kiln on the 5th"));
    assert_eq!(
        ok(&aiko, json!({"action": "email_approvals", "post": news}))[0]["answers"],
        json!([]),
        "opening the link answers nothing"
    );
    let token_path = path.split('?').next().unwrap();
    let done = http
        .post(format!("{url}{token_path}"))
        .form(&[("answer", "approve"), ("reason", "Fine by me")])
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(done.contains("Recorded"), "{done}");
    let again = http
        .post(format!("{url}{token_path}"))
        .form(&[("answer", "reject")])
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(again.contains("Already answered"), "one time only: {again}");
    let a = ok(
        &ken,
        json!({"action": "email_approvals", "request": req["request"]}),
    );
    let ans = &a[0]["answers"][0];
    assert_eq!(
        (
            ans["approve"].as_bool(),
            ans["assurance"].as_str(),
            ans["satisfies"].as_bool(),
            ans["via"].as_str()
        ),
        (Some(true), Some("email"), Some(true), Some("link")),
        "{a}"
    );
    assert_eq!(ans["reason"], "Fine by me");
    assert_eq!(a[0]["satisfied"], true);
    // A comment on the post records it.
    let recorded = (0..40).any(|_| {
        ok(&aiko, json!({"action": "sync"}));
        let tree = ok(&aiko, json!({"action": "tree", "post": news}));
        let found = tree["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["card"]["kind"] == "email_approval" && field(c, "Assurance") == "email");
        if !found {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        found
    });
    assert!(recorded, "no email_approval comment");

    // An approval by reply, for an action kept for native approvals: it is
    // recorded with email assurance and doesn't count.
    let req = ok(
        &aiko,
        json!({"action": "email_approval", "post": news, "approval": "release"}),
    );
    assert_eq!(req["native"], true);
    let ask = wait_sent(&sent, "the release approval", |v| {
        v["to"] == "ann@example.net"
            && v["subject"]
                .as_str()
                .unwrap_or("")
                .starts_with("Approval asked: release")
    });
    assert!(ask["text"]
        .as_str()
        .unwrap()
        .contains("needs an approval in Blastfurnace itself"));
    let r = mail.send(&mime(
        "Ann Lee <ann@example.net>",
        ask["reply_to"].as_str().unwrap(),
        "Re: Approval asked",
        "ann2@example.net",
        "",
        PASS,
        "Approve\r\nGo ahead.\r\n\r\nOn Fri, Kiln wrote:\r\n> Approve: http://…",
    ));
    assert_eq!(r["action"], "approval", "{r}");
    let a = ok(
        &aiko,
        json!({"action": "email_approvals", "request": req["request"]}),
    );
    let ans = &a[0]["answers"][0];
    assert_eq!(
        (
            ans["approve"].as_bool(),
            ans["assurance"].as_str(),
            ans["satisfies"].as_bool(),
            ans["via"].as_str()
        ),
        (Some(true), Some("email"), Some(false), Some("reply")),
        "{a}"
    );
    assert_eq!(a[0]["satisfied"], false);

    // Reply by email: Aiko sends Mia's thread an answer; Mia's reply comes
    // back on her reply address even when the space takes no guests.
    ok(
        &aiko,
        json!({"action": "space_mail_set", "space": space, "guests": "off"}),
    );
    let e: Value = serde_json::from_str(
        &aiko.call_json(
            &json!({"action": "email_post", "post": guest_post, "to": ["someone@example.com"]})
                .to_string(),
        ),
    )
    .unwrap();
    assert!(
        e["error"].as_str().unwrap().contains("isn't a stakeholder"),
        "{e}"
    );
    let out = ok(
        &aiko,
        json!({"action": "email_post", "post": guest_post, "note": "Thanks Mia, yes please."}),
    );
    assert_eq!(out["to"], json!(["mia@example.org"]));
    let to_mia = wait_sent(&sent, "the reply to Mia", |v| v["to"] == "mia@example.org");
    assert_eq!(to_mia["subject"], "Re: Can I help?");
    assert_eq!(to_mia["headers"]["In-Reply-To"], "<s1@example.org>");
    assert!(to_mia["text"]
        .as_str()
        .unwrap()
        .starts_with("Thanks Mia, yes please."));
    let r = mail.send(&mime(
        "Mia <mia@example.org>",
        to_mia["reply_to"].as_str().unwrap(),
        "Re: Can I help?",
        "s2@example.org",
        "",
        "mx.example.com; dkim=pass header.d=example.org; dmarc=pass",
        "Great, I'll come Tuesday.",
    ));
    assert_eq!(
        (r["action"].as_str(), r["post"].as_str()),
        (Some("comment"), Some(guest_post.as_str())),
        "{r}"
    );
    let outbox = ok(&aiko, json!({"action": "mail_outbox", "space": space}));
    assert!(
        outbox
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["purpose"] == "email_post" && m["status"] == "sent"),
        "{outbox}"
    );

    // Moderation: held for a space admin, then posted as a guest's.
    ok(
        &aiko,
        json!({"action": "space_mail_set", "space": space, "guests": "moderate"}),
    );
    let r = mail.send(&mime(
        "Noa <noa@example.org>",
        &addr,
        "Selling bricks",
        "noa1@example.org",
        "",
        PASS,
        "Cheap bricks.",
    ));
    assert_eq!(r["action"], "held", "{r}");
    let held = ok(&aiko, json!({"action": "mail_held", "space": space}));
    assert_eq!(held[0]["subject"], "Selling bricks");
    let e: Value = serde_json::from_str(&ken.call_json(
        &json!({"action": "mail_moderate", "id": held[0]["id"], "accept": true}).to_string(),
    ))
    .unwrap();
    assert_eq!(e["ok"], false);
    let r = ok(
        &aiko,
        json!({"action": "mail_moderate", "id": held[0]["id"], "accept": true}),
    );
    assert_eq!(r["sender"], "guest", "{r}");
    let p = find_post(&aiko, &space, r["post"].as_str().unwrap());
    assert!(field(&p, "Note").contains("accepted by @aiko"));
    assert_eq!(
        ok(&aiko, json!({"action": "mail_held", "space": space})),
        json!([])
    );

    // Removing a stakeholder ends her reply addresses.
    ok(
        &aiko,
        json!({"action": "stakeholder_remove", "space": space, "email": "ann@example.net"}),
    );
    let r = mail.send(&mime(
        "Ann Lee <ann@example.net>",
        &reply_to,
        "Re: again",
        "ann3@example.net",
        "",
        PASS,
        "Still there?",
    ));
    assert_eq!(r["accepted"], false, "{r}");
}
