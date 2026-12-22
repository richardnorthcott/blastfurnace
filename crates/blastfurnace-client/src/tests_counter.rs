// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: The Counter's widget, public API, mail, SLAs and reports.

use super::tests::{client, err, ok, tiny_server, Handler};
use super::*;
use hmac::Mac;
use serde_json::{json, Value};
use sha2::Digest;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const PASS: &str = "mx.example.com; spf=pass smtp.mailfrom=example.org; dkim=pass header.d=example.org header.s=s1; dmarc=pass header.from=example.org";
const HOUR: i64 = 3_600_000;
const MIN: i64 = 60_000;
/// Monday 2026-12-14, 09:00 UTC.
const T0: i64 = 1_797_238_800_000;

/// A server whose handle the test keeps, to move the desk's clock.
fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    crate::tests::note_setup(&srv, &format!("http://{addr}"));
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), srv, dir)
}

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

static NEXT_IP: AtomicU32 = AtomicU32::new(1);

/// A fresh documentation address for each public call, so the per-address
/// limits (shared by every test in this process) don't trip.
fn fresh_ip() -> String {
    let n = NEXT_IP.fetch_add(1, Ordering::SeqCst);
    format!("198.51.{}.{}", 100 + n / 250, n % 250 + 1)
}

/// The desk's public API, as a customer's app calls it.
struct Desk {
    api: String,
    http: reqwest::blocking::Client,
}

impl Desk {
    fn new(url: &str, slug: &str) -> Desk {
        Desk {
            api: format!("{url}/v1/public/desk/{slug}"),
            http: crate::tests::http(),
        }
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
        ip: Option<&str>,
    ) -> (u16, Value) {
        let ip = ip.map(String::from).unwrap_or_else(fresh_ip);
        let mut rb = match method {
            "GET" => self.http.get(format!("{}{path}", self.api)),
            _ => self.http.post(format!("{}{path}", self.api)),
        }
        .header("x-forwarded-for", ip);
        for (k, v) in headers {
            rb = rb.header(*k, *v);
        }
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let r = rb.send().unwrap();
        let code = r.status().as_u16();
        (code, r.json().unwrap_or(Value::Null))
    }

    /// Does the proof of work for one write.
    fn stamp(&self) -> (String, String) {
        let (code, s) = self.call("GET", "/stamp", None, &[], None);
        assert_eq!(code, 200, "{s}");
        let (stamp, bits) = (s["stamp"].as_str().unwrap(), s["bits"].as_u64().unwrap());
        for i in 0u64.. {
            let h = sha2::Sha256::digest(format!("{stamp}:{i}").as_bytes());
            let mut z = 0;
            for b in h.iter() {
                if *b == 0 {
                    z += 8;
                } else {
                    z += b.leading_zeros();
                    break;
                }
            }
            if z as u64 >= bits {
                return (stamp.to_string(), i.to_string());
            }
        }
        unreachable!()
    }

    /// A write with a fresh stamp.
    fn write(&self, path: &str, mut body: Value, headers: &[(&str, &str)]) -> (u16, Value) {
        self.write_from(path, &mut body, headers, None)
    }

    fn write_from(
        &self,
        path: &str,
        body: &mut Value,
        headers: &[(&str, &str)],
        ip: Option<&str>,
    ) -> (u16, Value) {
        let (s, n) = self.stamp();
        body["stamp"] = json!(s);
        body["nonce"] = json!(n);
        self.call("POST", path, Some(body.clone()), headers, ip)
    }

    fn ok_write(&self, path: &str, body: Value, headers: &[(&str, &str)]) -> Value {
        let (code, v) = self.write(path, body, headers);
        assert_eq!(code, 200, "{path}: {v}");
        v
    }
}

fn setup_space(url: &str, dir: &tempfile::TempDir, handle: &str) -> (Client, String) {
    let c = client(dir, handle);
    ok(
        &c,
        json!({"action": "register", "server": url, "handle": handle, "name": "Aiko Mori", "password": "correct horse battery"}),
    );
    let space = ok(
        &c,
        json!({"action": "create_space", "name": "Help Desk", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&c, json!({"action": "sync"}));
    ok(
        &c,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    (c, space)
}

fn tree_comments(c: &Client, post: &str) -> Vec<Value> {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "tree", "post": post}))["comments"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn wait_comment(c: &Client, post: &str, f: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..40 {
        if let Some(x) = tree_comments(c, post).into_iter().find(|x| f(x)) {
            return x;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("no such comment on {post}: {:?}", tree_comments(c, post));
}

fn ticket_by_number(c: &Client, space: &str, n: i64) -> Value {
    let desk = ok(c, json!({"action": "counter", "space": space}));
    desk["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["number"] == n)
        .unwrap_or_else(|| panic!("no ticket #{n} in {desk}"))
        .clone()
}

/// Captures what a stand-in relay (or notify address) is sent.
fn catcher() -> (String, Arc<Mutex<Vec<Value>>>) {
    let got: Arc<Mutex<Vec<Value>>> = Arc::default();
    let g = got.clone();
    let handler: Arc<Handler> = Arc::new(move |_m, _p, _h, body| {
        g.lock()
            .unwrap()
            .push(serde_json::from_slice(body).unwrap_or_default());
        (200, vec![], "{}".into())
    });
    (tiny_server(handler), got)
}

fn wait_for(got: &Arc<Mutex<Vec<Value>>>, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..80 {
        if let Some(v) = got.lock().unwrap().iter().rev().find(|v| f(v)) {
            return v.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("nothing like {what}; got {:?}", got.lock().unwrap());
}

/// The token after `key=` in a link.
fn fragment(text: &str, key: &str) -> String {
    let i = text
        .find(&format!("#{key}="))
        .unwrap_or_else(|| panic!("no #{key}= in {text}"))
        + key.len()
        + 2;
    text[i..]
        .split(|c: char| c.is_whitespace() || c == '&')
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn counter_widget_and_sdk() {
    let (url, _srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space) = setup_space(&url, &dir, "aiko");
    let (notify, events) = catcher();

    // Origins must be origins.
    let e = err(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "widget_origins": ["http://shop.example.com"]}),
    );
    assert!(e["error"].as_str().unwrap().contains("origin"), "{e}");
    let set = ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "name": "Help", "pow_bits": 8,
               "widget_origins": ["https://Shop.Example.com/"], "notify_url": format!("{notify}/notify")}),
    );
    assert_eq!(
        set["config"]["widget_origins"],
        json!(["https://shop.example.com"])
    );
    assert_eq!(
        set["widget"]["snippet"],
        "<script src=\"http://127.0.0.1/desk/help/widget.js\" async></script>"
    );
    // Settings left out keep their values.
    let set = ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "welcome": "Hello"}),
    );
    assert_eq!(set["config"]["name"], "Help");
    assert_eq!(set["config"]["pow_bits"], 8);
    assert_eq!(
        set["config"]["widget_origins"][0],
        "https://shop.example.com"
    );

    // The widget script: served for the desk, with the right headers.
    let http = crate::tests::http();
    let r = http
        .get(format!("{url}/desk/help/widget.js"))
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert_eq!(r.headers()["cross-origin-resource-policy"], "cross-origin");
    assert!(r.headers().get("set-cookie").is_none());
    let js = r.text().unwrap();
    assert!(
        js.contains(r#"var origins = ["https://shop.example.com"];"#),
        "{js}"
    );
    assert!(js.contains("e.origin !== base") && js.contains("postMessage(m, base)"));
    assert!(!js.contains("{{"));
    // From a site that may embed it, and one that may not.
    let r = http
        .get(format!("{url}/desk/help/widget.js"))
        .header("origin", "https://shop.example.com")
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["access-control-allow-origin"],
        "https://shop.example.com"
    );
    let r = http
        .get(format!("{url}/desk/help/widget.js"))
        .header("origin", "https://evil.example.net")
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        http.get(format!("{url}/desk/nope/widget.js"))
            .send()
            .unwrap()
            .status(),
        404
    );

    // The frame may be framed only by the listed origin; the page alone by nobody.
    let r = http.get(format!("{url}/desk/help?embed=1")).send().unwrap();
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        csp.contains("frame-ancestors https://shop.example.com"),
        "{csp}"
    );
    assert!(csp.contains("script-src 'nonce-") && !csp.contains("script-src 'unsafe-inline'"));
    let nonce = csp
        .split("'nonce-")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap()
        .to_string();
    let html = r.text().unwrap();
    assert!(html.contains(&format!("<script nonce=\"{nonce}\">")));
    assert!(
        html.contains("EMBED=true") && html.contains(r#"ORIGINS=["https://shop.example.com"]"#)
    );
    let r = http.get(format!("{url}/desk/help")).send().unwrap();
    assert!(r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    // The JavaScript client.
    let r = http.get(format!("{url}/desk/help/sdk.js")).send().unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.text().unwrap().contains("P.openTicket"));

    // CORS: the listed origin only, and never with credentials.
    let pre = |origin: &str| {
        http.request(
            reqwest::Method::OPTIONS,
            format!("{url}/v1/public/desk/help/tickets"),
        )
        .header("origin", origin)
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "content-type")
        .send()
        .unwrap()
    };
    let r = pre("https://shop.example.com");
    assert_eq!(r.status(), 204);
    assert_eq!(
        r.headers()["access-control-allow-origin"],
        "https://shop.example.com"
    );
    assert!(r.headers()["access-control-allow-headers"]
        .to_str()
        .unwrap()
        .contains("x-counter-token"));
    assert!(r
        .headers()
        .get("access-control-allow-credentials")
        .is_none());
    assert_eq!(pre("https://evil.example.net").status(), 403);
    let r = http
        .get(format!("{url}/v1/public/desk/help"))
        .header("origin", "https://evil.example.net")
        .send()
        .unwrap();
    assert!(r.headers().get("access-control-allow-origin").is_none());

    // The SDK: open a ticket with a stamp, read it and add to it by its token.
    let desk = Desk::new(&url, "help");
    let (code, _) = desk.call(
        "POST",
        "/tickets",
        Some(json!({"email": "mia@example.org", "subject": "x", "body": "y", "stamp": "1.ab", "nonce": "0"})),
        &[],
        None,
    );
    assert_eq!(code, 400, "a bad stamp is refused");
    let t = desk.ok_write(
        "/tickets",
        json!({"name": "Mia Lane", "email": "mia@example.org", "kind": "bug", "subject": "The export button does nothing", "body": "Clicking Export does nothing on Safari."}),
        &[],
    );
    let token = t["token"].as_str().unwrap().to_string();
    let number = t["number"].as_i64().unwrap();
    assert!(t["follow"]
        .as_str()
        .unwrap()
        .starts_with("http://127.0.0.1/desk/help#t="));
    let (code, mine) = desk.call("GET", "/ticket", None, &[("x-counter-token", &token)], None);
    assert_eq!(code, 200, "{mine}");
    assert_eq!(mine["number"], number);
    assert_eq!(mine["messages"].as_array().unwrap().len(), 1);
    // The old query form still works.
    let (code, _) = desk.call(
        "GET",
        &format!("/ticket?token={}", enc(&token)),
        None,
        &[],
        None,
    );
    assert_eq!(code, 200);
    let ok_reply = desk.ok_write(
        "/ticket",
        json!({"body": "It happens on Firefox too."}),
        &[("x-counter-token", &token)],
    );
    assert_eq!(ok_reply["ok"], true);
    let (_, mine) = desk.call("GET", "/ticket", None, &[("x-counter-token", &token)], None);
    assert_eq!(mine["messages"].as_array().unwrap().len(), 2);
    // A wrong token reads nothing and adds nothing.
    let (code, _) = desk.call(
        "GET",
        "/ticket",
        None,
        &[("x-counter-token", "not-a-real-ticket-token")],
        None,
    );
    assert_eq!(code, 404);
    let (code, _) = desk.write(
        "/ticket",
        json!({"body": "sneaky"}),
        &[("x-counter-token", "not-a-real-ticket-token")],
    );
    assert_eq!(code, 404);
    // The team sees it with its SLA.
    let tk = ticket_by_number(&aiko, &space, number);
    assert_eq!(tk["sla"]["state"], "ok", "{tk}");
    assert!(tk["sla"]["first_response_due"].as_i64().is_some());
    assert_eq!(tk["source"], "web");

    // A link to all my tickets, sent through the notify address here.
    let (code, v) = desk.write("/link", json!({"email": "mia@example.org"}), &[]);
    assert_eq!(code, 200, "{v}");
    let ev = wait_for(&events, "customer_link", |v| v["event"] == "customer_link");
    assert_eq!(ev["to"], "mia@example.org");
    let customer = fragment(ev["link"].as_str().unwrap(), "c");
    let (code, list) = desk.call(
        "GET",
        "/mine",
        None,
        &[("x-counter-customer", &customer)],
        None,
    );
    assert_eq!(code, 200, "{list}");
    assert_eq!(list["email"], "mia@example.org");
    assert_eq!(list["tickets"][0]["number"], number);
    assert_eq!(list["tickets"][0]["token"], token.as_str());
    let (code, _) = desk.call(
        "GET",
        "/mine",
        None,
        &[(
            "x-counter-customer",
            "0000000000000000aaaaaaaaaaaaaaaaaaaaaaaa",
        )],
        None,
    );
    assert_eq!(code, 401);
    // Someone with no tickets gets the same answer, and no mail.
    let n = events.lock().unwrap().len();
    let (code, _) = desk.write("/link", json!({"email": "nobody@example.org"}), &[]);
    assert_eq!(code, 200);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(events.lock().unwrap().len(), n);

    // The Forecourt: topics wait for review by default.
    let (code, v) = desk.write(
        "/forum",
        json!({"name": "Mia Lane", "email": "mia@example.org", "kind": "bug", "subject": "x", "body": "y"}),
        &[],
    );
    assert_eq!(code, 400, "only questions and suggestions: {v}");
    let review = desk.ok_write(
        "/forum",
        json!({"name": "Mia Lane", "email": "mia@example.org", "kind": "suggestion", "subject": "Dark mode", "body": "Please add a dark mode."}),
        &[],
    );
    assert_eq!(
        (review["public"].as_bool(), review["review"].as_bool()),
        (Some(false), Some(true))
    );
    let tk = ticket_by_number(&aiko, &space, review["number"].as_i64().unwrap());
    assert_eq!(
        (tk["wants_public"].as_bool(), tk["public"].as_bool()),
        (Some(true), Some(false))
    );
    assert_eq!(tk["source"], "forum");
    // Open posting puts topics straight on The Forecourt.
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "forum_posting": "open"}),
    );
    let topic = desk.ok_write(
        "/forum",
        json!({"name": "Ken Ito", "email": "ken@example.org", "kind": "suggestion", "subject": "CSV export", "body": "Export tickets as CSV."}),
        &[],
    );
    assert_eq!(topic["public"], true);
    let tn = topic["number"].as_i64().unwrap();
    let (_, f) = desk.call("GET", "/forum?q=CSV", None, &[], None);
    assert_eq!(f["topics"].as_array().unwrap().len(), 1, "{f}");
    assert_eq!(f["topics"][0]["votes"], 0);
    let (_, f) = desk.call("GET", "/forum?q=nothing-like-this", None, &[], None);
    assert_eq!(f["topics"].as_array().unwrap().len(), 0);
    // Votes: once per address, once per customer; and taken back.
    let ip = fresh_ip();
    let (code, v) = desk.write_from("/forum/vote", &mut json!({"number": tn}), &[], Some(&ip));
    assert_eq!((code, v["votes"].as_i64()), (200, Some(1)), "{v}");
    let (_, v) = desk.write_from("/forum/vote", &mut json!({"number": tn}), &[], Some(&ip));
    assert_eq!(v["votes"], 1);
    let (_, v) = desk.write(
        "/forum/vote",
        json!({"number": tn}),
        &[("x-counter-customer", &customer)],
    );
    assert_eq!(v["votes"], 2);
    let (code, _) = desk.write(
        "/forum/vote",
        json!({"number": tn}),
        &[(
            "x-counter-customer",
            "0000000000000000aaaaaaaaaaaaaaaaaaaaaaaa",
        )],
    );
    assert_eq!(code, 401);
    let (_, v) = desk.write_from(
        "/forum/vote",
        &mut json!({"number": tn, "up": false}),
        &[],
        Some(&ip),
    );
    assert_eq!(v["votes"], 1);
    // Only public topics take votes.
    let (code, _) = desk.write("/forum/vote", json!({"number": number}), &[]);
    assert_eq!(code, 404);
    let (_, f) = desk.call("GET", "/forum?sort=votes", None, &[], None);
    assert_eq!(f["topics"][0]["number"], tn);
    assert_eq!(f["posting"], "open");
}

#[test]
fn counter_mail_end_to_end() {
    let (url, _srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space) = setup_space(&url, &dir, "aiko");
    let (relay, sent) = catcher();
    let chan = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "email", "send_url": format!("{relay}/send"), "from": "furnace@mail.example.com"}),
    );
    let secret = chan["show_once"]["inbound_secret"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "mail_settings", "domain": "mail.example.com", "authserv_id": "mx.example.com"}),
    );
    let set = ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "name": "Help", "pow_bits": 8}),
    );
    assert_eq!(set["mail_address"], "help+desk@mail.example.com");
    let http = crate::tests::http();
    let inbound = |raw: &str| -> Value {
        let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(raw.as_bytes());
        let r = http
            .post(format!("{url}/v1/mail/inbound"))
            .header("content-type", "message/rfc822")
            .header(
                "x-blastfurnace-signature",
                format!("sha256={}", hex::encode(m.finalize().into_bytes())),
            )
            .body(raw.to_string())
            .send()
            .unwrap();
        assert_eq!(r.status(), 200);
        r.json().unwrap()
    };
    let mime = |from: &str, to: &str, subject: &str, id: &str, extra: &str, body: &str| {
        format!(
            "Authentication-Results: {PASS}\r\nFrom: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\nDate: Fri, 18 Dec 2026 09:00:00 +0000\r\nMIME-Version: 1.0\r\n{extra}Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
        )
    };

    // Mail to the desk's address opens a ticket, not a post.
    let first = mime(
        "Mia Lane <mia@example.org>",
        "help+desk@mail.example.com",
        "Invoice is wrong",
        "c1@example.org",
        "",
        "My December invoice charges me twice.",
    );
    let r = inbound(&first);
    assert_eq!(
        (r["accepted"].as_bool(), r["action"].as_str()),
        (Some(true), Some("ticket")),
        "{r}"
    );
    let number = r["ticket"].as_i64().unwrap();
    let post = r["post"].as_str().unwrap().to_string();
    assert_eq!(inbound(&first)["duplicate"], true);
    let tk = ticket_by_number(&aiko, &space, number);
    assert_eq!(tk["email"], "mia@example.org");
    assert_eq!(tk["source"], "email");
    assert_eq!(tk["subject"], "Invoice is wrong");

    // Internal talk stays inside: a plain comment goes nowhere.
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Billing bug again? Check the retry job."}),
    );
    // A staff reply goes out by mail, with a reply address for this customer.
    let tid = tk["id"].as_str().unwrap();
    ok(
        &aiko,
        json!({"action": "ticket_reply", "ticket": tid, "body": "Sorry about that, we've refunded the second charge."}),
    );
    let out = wait_for(&sent, "the staff reply", |v| {
        v["to"] == "mia@example.org" && v["text"].as_str().unwrap_or("").contains("refunded")
    });
    assert_eq!(out["subject"], format!("Re: [#{number}] Invoice is wrong"));
    let reply_to = out["reply_to"].as_str().unwrap().to_string();
    assert!(
        reply_to.starts_with("help+desk+r_") && reply_to.ends_with("@mail.example.com"),
        "{reply_to}"
    );
    assert!(out["text"].as_str().unwrap().contains("/desk/help#t="));
    assert!(!out["text"].as_str().unwrap().contains("retry job"));
    assert_eq!(out["headers"]["In-Reply-To"], "<c1@example.org>");
    let out_id = out["message_id"]
        .as_str()
        .unwrap()
        .trim_matches(['<', '>'])
        .to_string();
    assert!(sent
        .lock()
        .unwrap()
        .iter()
        .all(|v| !v["text"].as_str().unwrap_or("").contains("retry job")));

    // The customer answers on the reply address: a customer message.
    let r = inbound(&mime(
        "Mia Lane <mia@example.org>",
        &reply_to,
        "Re: [#1000] Invoice is wrong",
        "c2@example.org",
        "",
        "Thanks, I see the refund.\r\n\r\nOn Fri, Help wrote:\r\n> Sorry about that",
    ));
    assert_eq!(r["action"], "ticket_reply", "{r}");
    assert_eq!(r["ticket"], number);
    // And by In-Reply-To, to the plain desk address.
    let r = inbound(&mime(
        "Mia Lane <mia@example.org>",
        "help+desk@mail.example.com",
        "Re: Invoice is wrong",
        "c3@example.org",
        &format!("In-Reply-To: <{out_id}>\r\nReferences: <{out_id}>\r\n"),
        "One more question about VAT.",
    ));
    assert_eq!(r["action"], "ticket_reply", "{r}");
    let detail = ok(&aiko, json!({"action": "ticket", "ticket": tid}));
    let msgs: Vec<(bool, String)> = detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["customer"].as_bool().unwrap(),
                m["body"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(msgs.len(), 4, "{msgs:?}");
    assert_eq!(msgs[2], (true, "Thanks, I see the refund.".into()));
    assert_eq!(msgs[3], (true, "One more question about VAT.".into()));
    assert!(msgs.iter().all(|(_, b)| !b.contains("retry job")));
    let bodies: Vec<String> = tree_comments(&aiko, &post)
        .iter()
        .filter_map(|c| c["body"].as_str().map(String::from))
        .collect();
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("Thanks, I see the refund.")),
        "{bodies:?}"
    );
    // A reply address works only for the address it was made for.
    let r = inbound(&mime(
        "Eve <eve@example.org>",
        &reply_to,
        "Re: Invoice",
        "e1@example.org",
        "",
        "Let me in",
    ));
    assert_eq!(
        (r["accepted"].as_bool(), r["reason"].as_str()),
        (Some(false), Some("bad_reply_address")),
        "{r}"
    );
    // [#n] in the subject from someone else opens a new ticket instead.
    let r = inbound(&mime(
        "Eve <eve@example.org>",
        "help+desk@mail.example.com",
        &format!("Re: [#{number}] Invoice"),
        "e2@example.org",
        "",
        "Hello",
    ));
    assert_eq!(r["action"], "ticket", "{r}");
    assert_ne!(r["ticket"], number);

    // Outsiders writing to the space's own address open tickets too.
    let sm = ok(
        &aiko,
        json!({"action": "space_mail_set", "space": space, "enabled": true}),
    );
    let r = inbound(&mime(
        "Ken Ito <ken@example.org>",
        sm["address"].as_str().unwrap(),
        "Login loop",
        "k1@example.org",
        "",
        "I keep getting sent back to the login page.",
    ));
    assert_eq!(r["action"], "ticket", "{r}");
    // A ticket's reply token doesn't work on the space's own address, so a
    // customer can't join the thread that way.
    let tok = reply_to
        .split("+r_")
        .nth(1)
        .unwrap()
        .split('@')
        .next()
        .unwrap();
    let r = inbound(&mime(
        "Mia Lane <mia@example.org>",
        &sm["address"]
            .as_str()
            .unwrap()
            .replace('@', &format!("+r_{tok}@")),
        "Re: Invoice",
        "c4@example.org",
        "",
        "Let me see the thread",
    ));
    assert_eq!(r["reason"], "bad_reply_address", "{r}");

    // The desk's own mail switch.
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "mail": false}),
    );
    let r = inbound(&mime(
        "Ken Ito <ken@example.org>",
        "help+desk@mail.example.com",
        "Hello?",
        "k2@example.org",
        "",
        "Anyone?",
    ));
    assert_eq!(r["reason"], "disabled", "{r}");
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "help", "mail": true}),
    );

    // The signed desk mail-in (Syrup, Butter) still works.
    let body = json!({"from": "lee@example.org", "name": "Lee", "subject": "From Syrup", "body": "Hi from Syrup"}).to_string();
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(
        set["email_secret"].as_str().unwrap().as_bytes(),
    )
    .unwrap();
    m.update(body.as_bytes());
    let sig = format!("sha256={}", hex::encode(m.finalize().into_bytes()));
    let send = || -> Value {
        let r = http
            .post(format!("{url}/v1/public/desk/help/email"))
            .header("content-type", "application/json")
            .header("x-blastfurnace-signature", &sig)
            .body(body.clone())
            .send()
            .unwrap();
        assert_eq!(r.status(), 200);
        r.json().unwrap()
    };
    let v = send();
    assert!(v["number"].as_i64().unwrap() > number);
    // A copy of the same delivery opens nothing.
    assert_eq!(send()["duplicate"], true);

    // The link to all my tickets, by project mail.
    let desk = Desk::new(&url, "help");
    let (code, v) = desk.write("/link", json!({"email": "mia@example.org"}), &[]);
    assert_eq!(code, 200, "{v}");
    let link = wait_for(&sent, "the customer link", |v| {
        v["to"] == "mia@example.org" && v["subject"] == "Your tickets at Help"
    });
    let customer = fragment(link["text"].as_str().unwrap(), "c");
    let (code, list) = desk.call(
        "GET",
        "/mine",
        None,
        &[("x-counter-customer", &customer)],
        None,
    );
    assert_eq!(code, 200, "{list}");
    assert_eq!(list["tickets"].as_array().unwrap().len(), 1);
}

/// The fixed times a ticket moves at, from T0.
fn at(srv: &blastfurnace_server::Shared, ms: i64) {
    blastfurnace_server::desk::sla::set_clock(srv, Some(T0 + ms)).unwrap();
}

fn tick(srv: &blastfurnace_server::Shared) -> Vec<Value> {
    blastfurnace_server::desk::sla::run(srv).unwrap()["alerts"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn counter_sla_and_reports() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space) = setup_space(&url, &dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let e = err(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "ops", "sla_hours": {"urgent": 0}}),
    );
    assert!(e["error"].as_str().unwrap().contains("sla_hours"), "{e}");
    let e = err(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "ops", "business_hours": {"start": "18:00", "end": "09:00"}}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("business hours"),
        "{e}"
    );
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "ops", "name": "Ops", "pow_bits": 8,
               "sla_hours": {"urgent": 4, "high": 8, "normal": 8, "low": 24},
               "resolution_hours": {"urgent": 24, "high": 48, "normal": 48, "low": 96},
               "sla_warn_percent": 75}),
    );
    // Business hours set, then turned off with false (and with {}).
    for off in [json!(false), json!({})] {
        let on = ok(
            &aiko,
            json!({"action": "counter_setup", "space": space, "slug": "ops",
                   "business_hours": {"days": [1, 2, 3, 4, 5], "start": "09:00", "end": "17:00", "tz_offset_minutes": 540}}),
        );
        assert!(!on["config"]["business_hours"].is_null(), "{on}");
        let cfg = ok(
            &aiko,
            json!({"action": "counter_setup", "space": space, "slug": "ops", "business_hours": off}),
        );
        assert!(cfg["config"]["business_hours"].is_null(), "{cfg}");
        assert_eq!(cfg["config"]["sla_warn_percent"], 75, "other settings stay");
    }
    let desk = Desk::new(&url, "ops");
    let open = |srv: &blastfurnace_server::Shared,
                ms: i64,
                who: &str,
                subject: &str|
     -> (i64, String) {
        at(srv, ms);
        let t = desk.ok_write(
            "/tickets",
            json!({"name": who, "email": format!("{}@example.org", who.to_lowercase()), "subject": subject, "body": "Details inside."}),
            &[],
        );
        let n = t["number"].as_i64().unwrap();
        (
            n,
            ticket_by_number(&aiko, &space, n)["id"]
                .as_str()
                .unwrap()
                .to_string(),
        )
    };
    // Three tickets, opened at T0.
    let (na, a) = open(&srv, 0, "Ann", "Site is down");
    let (nb, b) = open(&srv, 0, "Bo", "How do I export?");
    let (nc, c) = open(&srv, 0, "Cy", "Add a calendar view");
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": a, "priority": "urgent", "assignee": "aiko", "tags": ["Outage", "#web"]}),
    );
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": c, "kind": "suggestion", "tags": ["web"]}),
    );
    let sla = |id: &str| ok(&aiko, json!({"action": "ticket", "ticket": id}))["sla"].clone();
    let s = sla(&a);
    assert_eq!(s["state"], "ok");
    assert_eq!(s["first_response_due"], T0 + 4 * HOUR);
    assert_eq!(s["resolution_due"], T0 + 24 * HOUR);

    // C: answered at 1h, solved at 2h.
    at(&srv, HOUR);
    ok(
        &aiko,
        json!({"action": "ticket_reply", "ticket": c, "body": "Good idea, noted."}),
    );
    at(&srv, 2 * HOUR);
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": c, "status": "solved"}),
    );
    assert_eq!(sla(&c)["state"], "met");
    // B: waiting on the customer from 1h to 20h; the clock stands still.
    at(&srv, HOUR);
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": b, "status": "waiting"}),
    );

    // 3h05m: A is past 75% of its four hours: a warning card, and a nudge.
    at(&srv, 3 * HOUR + 5 * MIN);
    assert_eq!(sla(&a)["state"], "warning");
    let alerts = tick(&srv);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["level"], "warning");
    assert_eq!(alerts[0]["target"], "first_response");
    let post_a = ok(&aiko, json!({"action": "ticket", "ticket": a}))["post"]
        .as_str()
        .unwrap()
        .to_string();
    let card = wait_comment(&aiko, &post_a, |x| x["card"]["kind"] == "sla");
    assert!(
        card["body"]
            .as_str()
            .unwrap()
            .starts_with("@aiko ⏱ SLA warning"),
        "{card}"
    );
    assert!(tick(&srv).is_empty(), "a warning is posted once");
    let bellows = ok(&aiko, json!({"action": "bellows"}));
    assert!(bellows.to_string().contains("SLA warning"), "{bellows}");

    // Reduce noise at essential: a warning is a bot's post and stays out of
    // Needs you; the breach below gets in, though both say the same words.
    let needs_a = || {
        ok(&aiko, json!({"action": "sync"}));
        ok(&aiko, json!({"action": "lanes"}))["needs_you"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["card"]["id"] == post_a.as_str())
    };
    ok(&aiko, json!({"action": "noise_set", "level": "essential"}));
    assert!(!needs_a(), "a warning at essential");

    // 4h30m: breached.
    at(&srv, 4 * HOUR + 30 * MIN);
    let alerts = tick(&srv);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["level"], "breach");
    wait_comment(&aiko, &post_a, |x| {
        x["card"]["kind"] == "sla" && x["body"].as_str().unwrap_or("").contains("SLA missed")
    });
    assert_eq!(sla(&a)["state"], "breached");
    assert!(needs_a(), "a breach at essential");
    ok(&aiko, json!({"action": "noise_set", "level": "all"}));
    assert!(tick(&srv).is_empty());
    // B stood still while waiting.
    at(&srv, 20 * HOUR);
    let s = sla(&b);
    assert_eq!(
        (s["state"].as_str(), s["first_response_due"].as_i64()),
        (Some("paused"), None)
    );
    assert!(tick(&srv).iter().all(|x| x["ticket"] != b.as_str()));
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": b, "status": "open"}),
    );
    let s = sla(&b);
    assert_eq!(s["state"], "ok");
    assert_eq!(s["first_response_due"], T0 + 27 * HOUR);
    // A gets its late answer at 5h and is solved at 6h; B is answered at 21h.
    at(&srv, 5 * HOUR);
    ok(
        &aiko,
        json!({"action": "ticket_reply", "ticket": a, "body": "Back up now."}),
    );
    at(&srv, 6 * HOUR);
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": a, "status": "solved"}),
    );
    at(&srv, 21 * HOUR);
    ok(
        &aiko,
        json!({"action": "ticket_reply", "ticket": b, "body": "Use Export in the menu."}),
    );
    assert_eq!(sla(&a)["state"], "breached");
    assert_eq!(sla(&b)["state"], "ok");

    // C goes on The Forecourt and gets two votes.
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": c, "public": true}),
    );
    for _ in 0..2 {
        desk.ok_write("/forum/vote", json!({"number": nc}), &[]);
    }

    // The report, at 30h, for the first day and a half.
    at(&srv, 30 * HOUR);
    let r = ok(
        &ken,
        json!({"action": "desk_report", "space": space, "from": T0 - HOUR, "to": T0 + 30 * HOUR}),
    );
    let t = &r["totals"];
    assert_eq!(t["opened"], 3, "{r}");
    assert_eq!(t["closed"], 2);
    // First responses 1h, 5h, 21h; resolutions 2h, 6h.
    assert_eq!(t["median_first_response_ms"], 5 * HOUR);
    assert_eq!(t["median_resolution_ms"], 4 * HOUR);
    assert_eq!(
        (t["sla_met"].as_i64(), t["sla_breached"].as_i64()),
        (Some(1), Some(1))
    );
    assert_eq!(t["sla_met_percent"], 50.0);
    assert_eq!(r["by_priority"]["urgent"]["opened"], 1);
    assert_eq!(r["by_priority"]["urgent"]["sla_met_percent"], 0.0);
    assert_eq!(r["by_priority"]["normal"]["opened"], 2);
    assert_eq!(r["by_priority"]["normal"]["sla_met_percent"], 100.0);
    assert_eq!(r["by_owner"]["aiko"]["opened"], 1);
    assert_eq!(r["by_owner"]["(nobody)"]["opened"], 2);
    assert_eq!(r["by_tag"]["web"]["opened"], 2);
    assert_eq!(r["by_tag"]["web"]["median_first_response_ms"], 3 * HOUR);
    assert_eq!(r["by_tag"]["outage"]["closed"], 1);
    assert_eq!(r["top_suggestions"][0]["number"], nc);
    assert_eq!(r["top_suggestions"][0]["votes"], 2);
    // An empty period, and dates as days.
    let r = ok(
        &aiko,
        json!({"action": "desk_report", "space": space, "from": "2026-11-01", "to": "2026-12-01"}),
    );
    assert_eq!(r["totals"]["opened"], 0);
    assert!(r["totals"]["median_first_response_ms"].is_null());
    assert!(r["totals"]["sla_met_percent"].is_null());

    // The CSV: space admins only.
    let http = crate::tests::http();
    let csv = |c: &Client| {
        let sess = c.require_session().unwrap();
        http.get(format!(
            "{url}/v1/desk/report.csv?space={space}&from={}&to={}",
            T0 - HOUR,
            T0 + 30 * HOUR
        ))
        .bearer_auth(&sess.token)
        .send()
        .unwrap()
    };
    let r = csv(&aiko);
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/csv; charset=utf-8");
    let text = r.text().unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].starts_with("number,opened_at,closed_at"));
    assert!(lines[1].starts_with(&format!(
        "\"{na}\",\"2026-12-14T09:00:00Z\",\"2026-12-14T15:00:00Z\",\"question\",\"solved\",\"urgent\",\"aiko\",\"outage web\",\"300\",\"360\",\"breached\""
    )), "{}", lines[1]);
    assert!(!text.contains("example.org"), "no customer addresses");
    assert!(text.contains(&format!("\"{nb}\"")));
    assert_eq!(csv(&ken).status(), 403);
    // The same through the action, as text and to a file.
    let r = ok(
        &aiko,
        json!({"action": "desk_report_csv", "space": space, "from": T0 - HOUR, "to": T0 + 30 * HOUR}),
    );
    assert_eq!(r["rows"], 3);
    assert_eq!(r["csv"].as_str().unwrap(), text);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("report.csv");
    let r = ok(
        &aiko,
        json!({"action": "desk_report_csv", "space": space, "from": T0 - HOUR, "to": T0 + 30 * HOUR, "to_file": out.to_str().unwrap()}),
    );
    assert_eq!(r["rows"], 3);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), text);
    let e = err(&ken, json!({"action": "desk_report_csv", "space": space}));
    assert_eq!(e["code"], "forbidden", "{e}");
}

/// Ticket tokens are kept as SHA-256 hashes (security review item 11):
/// new ones are stored hashed, the database never holds the token, and a
/// ticket from before the
/// change (its token stored as it was) keeps its link after the server's
/// tables are upgraded in place.
#[test]
fn ticket_tokens_are_kept_hashed() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space) = setup_space(&url, &dir, "aiko");
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "vault", "name": "Vault", "pow_bits": 8}),
    );
    let desk = Desk::new(&url, "vault");
    let read = |token: &str| {
        desk.call("GET", "/ticket", None, &[("x-counter-token", token)], None)
            .0
    };
    let t = desk.ok_write(
        "/tickets",
        json!({"name": "Mia Lane", "email": "mia@example.org", "subject": "Locked out", "body": "My key stopped working."}),
        &[],
    );
    let token = t["token"].as_str().unwrap().to_string();
    let ticket = t["ticket"].as_str().unwrap_or("").to_string();
    assert_eq!(read(&token), 200);
    let sha = |t: &str| hex::encode(sha2::Sha256::digest(t.as_bytes()));
    let row = |srv: &blastfurnace_server::Shared| {
        srv.with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT id, token_hash, coalesce(legacy_hash, ''), id || number || post || token_hash || coalesce(legacy_hash, '') || name || email || subject FROM srv_tickets WHERE space = ?1",
                [&space],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            )?)
        })
        .unwrap()
    };
    let (id, hash, legacy, all) = row(&srv);
    if !ticket.is_empty() {
        assert_eq!(id, ticket);
    }
    assert_eq!(hash, sha(&token), "stored as its SHA-256");
    assert!(legacy.is_empty());
    assert!(!all.contains(&token), "the token itself isn't stored");

    // A ticket from before: its token was kept as it was, in `token`.
    let old = "OldRawTicketToken-kept-as-it-was-before-0point9";
    srv.with_store(|s| {
        s.conn().execute_batch(&format!(
            "DROP INDEX IF EXISTS srv_tickets_legacy;
             ALTER TABLE srv_tickets DROP COLUMN legacy_hash;
             ALTER TABLE srv_tickets RENAME COLUMN token_hash TO token;
             UPDATE srv_tickets SET token = '{old}' WHERE id = '{id}';"
        ))?;
        blastfurnace_server::db::migrate(s)
    })
    .unwrap();
    let (_, hash, legacy, all) = row(&srv);
    assert_eq!(legacy, sha(old), "the old token's hash is kept");
    assert_eq!(hash, sha(&token), "and the ticket's own token");
    assert!(!all.contains(old) && !all.contains(&token));
    // The link already sent keeps working, and so does the new token.
    assert_eq!(read(old), 200);
    assert_eq!(read(&token), 200);
    let (code, _) = desk.write(
        "/ticket",
        json!({"body": "Still locked out."}),
        &[("x-counter-token", old)],
    );
    assert_eq!(code, 200);
    assert_eq!(read("OldRawTicketToken-kept-as-it-was-before-0point8"), 404);
    // Running the upgrade again changes nothing.
    srv.with_store(|s| blastfurnace_server::db::migrate(s))
        .unwrap();
    assert_eq!(row(&srv).2, sha(old));
    assert_eq!(read(old), 200);

    // Opening a second ticket after the upgrade: hashed too.
    let t2 = desk.ok_write(
        "/tickets",
        json!({"name": "Mia Lane", "email": "mia@example.org", "subject": "Second", "body": "Another one."}),
        &[],
    );
    let token2 = t2["token"].as_str().unwrap().to_string();
    assert_ne!(token2, token);
    assert_eq!(read(&token2), 200);
    let n: i64 = srv
        .with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT count(*) FROM srv_tickets WHERE token_hash = ?1 OR instr(token_hash, ?2) > 0",
                [sha(&token2), token2.clone()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(n, 1, "only its hash");
}
