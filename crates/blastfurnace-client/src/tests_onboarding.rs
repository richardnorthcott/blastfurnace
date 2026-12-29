// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: getting onto a server. A stand-in relay takes the mail,
//! stand-in forges answer for Git accounts; nothing leaves this machine.

use super::local_paths_tests::connector_token;
use super::tests::{client, err, ok, tiny_server, Handler};
use super::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Answer = (u16, Vec<(String, String)>, String);
const PW: &str = "correct horse battery";

pub(crate) struct Srv {
    pub(crate) url: String,
    pub(crate) srv: Arc<blastfurnace_server::Server>,
    _dir: tempfile::TempDir,
    dir: tempfile::TempDir,
}

/// A server people join by invite, knowing its own address.
pub(crate) fn server() -> Srv {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "Kiln Works".into(),
            open_registration: false,
            public_url: url.clone(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    crate::tests::note_setup(&srv, &url);
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    Srv {
        url,
        srv,
        _dir: dir,
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Srv {
    pub(crate) fn client(&self, name: &str) -> Client {
        client(&self.dir, name)
    }

    /// The first account: a server admin.
    pub(crate) fn admin(&self) -> Client {
        let c = self.client("aiko");
        ok(
            &c,
            json!({"action": "register", "server": self.url, "handle": "aiko", "name": "Aiko", "password": PW}),
        );
        c
    }

    pub(crate) fn invite(&self, admin: &Client, handle: &str) -> Client {
        let code = ok(admin, json!({"action": "invite"}))["code"].clone();
        let c = self.client(handle);
        ok(
            &c,
            json!({"action": "register", "server": self.url, "handle": handle, "name": handle, "password": PW, "invite": code}),
        );
        c
    }

    pub(crate) fn sql(&self, q: &str) -> String {
        self.srv
            .with_store(|s| {
                Ok(s.conn()
                    .query_row(q, [], |r| r.get::<_, Option<String>>(0))?
                    .unwrap_or_default())
            })
            .unwrap()
    }

    /// Runs a statement, such as one that makes something old.
    pub(crate) fn exec(&self, q: &str) {
        self.srv
            .with_store(|s| Ok(s.conn().execute_batch(q)?))
            .unwrap();
    }

    /// POSTs as a browser elsewhere would, from `net`.
    fn raw(&self, path: &str, net: &str, body: &Value) -> (u16, Value) {
        let r = crate::tests::http()
            .post(format!("{}{path}", self.url))
            .header("x-forwarded-for", net)
            .json(body)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap_or(Value::Null))
    }
}

/// The relay: keeps what it is sent; while `hold` is set it doesn't answer.
#[derive(Clone)]
pub(crate) struct Relay {
    url: String,
    sent: Arc<Mutex<Vec<Value>>>,
    hold: Arc<AtomicBool>,
}

pub(crate) fn relay() -> Relay {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let hold = Arc::new(AtomicBool::new(false));
    let (s2, h2) = (sent.clone(), hold.clone());
    let handler: Arc<Handler> = Arc::new(move |_m, _p, _h, body| {
        while h2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        s2.lock()
            .unwrap()
            .push(serde_json::from_slice(body).unwrap_or_default());
        (200, vec![], "{}".into())
    });
    Relay {
        url: tiny_server(handler),
        sent,
        hold,
    }
}

impl Relay {
    pub(crate) fn connect(&self, admin: &Client) -> String {
        ok(
            admin,
            json!({"action": "set_channel_adapter", "kind": "email", "send_url": format!("{}/send", self.url), "from": "furnace@mail.example.com"}),
        )["show_once"]["inbound_secret"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// The `n`th mail (from 1) to an address.
    pub(crate) fn mail(&self, to: &str, n: usize) -> Value {
        for _ in 0..200 {
            let all = self.to(to);
            if all.len() >= n {
                return all[n - 1].clone();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("no mail {n} to {to}");
    }

    pub(crate) fn to(&self, to: &str) -> Vec<Value> {
        let all = self.sent.lock().unwrap();
        all.iter().filter(|m| m["to"] == to).cloned().collect()
    }
}

/// The code in a sign-in mail.
fn code(mail: &Value) -> String {
    let t = mail["text"].as_str().unwrap();
    let l = t.lines().find(|l| l.starts_with("    ")).unwrap();
    l.trim().to_string()
}

fn ticket(sv: &Srv, r: &Relay, c: &Client, email: &str, n: usize) -> Value {
    ok(
        c,
        json!({"action": "email_start", "server": sv.url, "email": email}),
    );
    let code = code(&r.mail(email, n));
    ok(
        c,
        json!({"action": "email_verify", "server": sv.url, "email": email, "code": code}),
    )
}

fn refused(v: &Value, part: &str) {
    assert!(v["error"].as_str().unwrap_or("").contains(part), "{v}");
}

#[test]
fn email_sign_in_says_nothing_before_the_code() {
    let sv = server();
    let aiko = sv.admin();
    // Offered only once mail works.
    let info = ok(&aiko, json!({"action": "server_info", "server": sv.url}));
    assert!(info["features"]["signin.email"].is_null(), "{info}");
    assert!(info["features"]["signup.git"].is_null());
    assert_eq!(info["features"]["pairing"], 1);
    assert_eq!(info["onboarding"]["email"], false);
    let ken = sv.client("ken-new");
    refused(
        &err(
            &ken,
            json!({"action": "email_start", "server": sv.url, "email": "ken@example.com"}),
        ),
        "doesn't sign in by email",
    );
    let r = relay();
    r.connect(&aiko);
    let info = ok(&aiko, json!({"action": "server_info", "server": sv.url}));
    assert_eq!(info["features"]["signin.email"], 1);
    assert_eq!(info["onboarding"]["email"], true);

    // Aiko links her address; nobody else sees it.
    let t = ticket(&sv, &r, &aiko, "aiko@example.com", 1);
    assert_eq!(t["accounts"], json!([]), "nothing is linked by itself: {t}");
    assert_eq!(t["may_register"], false);
    ok(
        &aiko,
        json!({"action": "identity_link", "ticket": t["ticket"]}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "identity"}))["email"]["email"],
        "aiko@example.com"
    );
    let mei = sv.invite(&aiko, "mei");
    assert!(!ok(&mei, json!({"action": "people"}))
        .to_string()
        .contains("aiko@example.com"));
    err(&mei, json!({"action": "account_emails"}));
    assert_eq!(
        ok(&aiko, json!({"action": "account_emails"}))["emails"][0]["email"],
        "aiko@example.com"
    );

    // With the relay stuck, a known and an unknown address get the same
    // answer at once: no account is looked for, and the mail goes after.
    r.hold.store(true, Ordering::SeqCst);
    let a = sv.raw(
        "/v1/signin/email",
        "198.51.100.1",
        &json!({"email": "aiko@example.com"}),
    );
    let b = sv.raw(
        "/v1/signin/email",
        "198.51.100.1",
        &json!({"email": "nobody@example.com"}),
    );
    r.hold.store(false, Ordering::SeqCst);
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!((a.0, keys(&a.1)), (b.0, keys(&b.1)));
    assert_eq!(a.1["sent"], b.1["sent"]);
    assert_eq!(a.1["digits"], b.1["digits"]);

    // Both are mailed, the code isn't in the subject, and neither it nor
    // the flow is kept in the clear.
    let m = r.mail("aiko@example.com", 2);
    let c = code(&m);
    let digits = c.replace(' ', "");
    assert_eq!(digits.len(), 8);
    assert!(!m["subject"].as_str().unwrap().contains(&c[..4]));
    r.mail("nobody@example.com", 1);
    let kept = sv.sql("SELECT group_concat(flow || code || email) FROM srv_signin_codes");
    assert!(!kept.contains(&digits) && !kept.contains(a.1["flow"].as_str().unwrap()));
    assert_eq!(
        sv.sql("SELECT cast(count(*) AS TEXT) FROM srv_mail_outbox"),
        "0"
    );

    // The code is bound to the flow that asked, and to the address.
    let verify = |email: &str, code: &str, flow: &Value, net: &str| {
        sv.raw(
            "/v1/signin/email/verify",
            net,
            &json!({"email": email, "code": code, "flow": flow}),
        )
    };
    let wrong = verify("aiko@example.com", &c, &b.1["flow"], "198.51.100.2");
    assert_eq!(wrong.0, 403);
    let other = verify("nobody@example.com", &c, &a.1["flow"], "198.51.100.2");
    assert_eq!(
        wrong, other,
        "a wrong flow, address or code is the same answer"
    );
    // Guesses without the flow don't use up the owner's tries.
    for _ in 0..8 {
        verify(
            "aiko@example.com",
            "00000000",
            &json!("guess"),
            "198.51.100.3",
        );
    }
    let good = verify("aiko@example.com", &c, &a.1["flow"], "198.51.100.2");
    assert_eq!(good.0, 200, "{}", good.1);
    assert_eq!(good.1["accounts"][0]["handle"], "aiko");
    assert!(good.1["accounts"][0]["id"].is_null());
    // Once only.
    assert_eq!(
        verify("aiko@example.com", &c, &a.1["flow"], "198.51.100.2").0,
        403
    );
    // Five tries, then even the right code is refused.
    let c = code(&r.mail("nobody@example.com", 1));
    for _ in 0..5 {
        assert_eq!(
            verify(
                "nobody@example.com",
                "11111111",
                &b.1["flow"],
                "198.51.100.4"
            )
            .0,
            403
        );
    }
    assert_eq!(
        verify("nobody@example.com", &c, &b.1["flow"], "198.51.100.4").0,
        403
    );
    // Tickets are hashed too.
    let t = good.1["ticket"].as_str().unwrap();
    assert!(!sv
        .sql("SELECT group_concat(hash) FROM srv_signin_tickets")
        .contains(t));
}

#[test]
fn email_codes_cannot_flood_anyone() {
    let sv = server();
    let aiko = sv.admin();
    let r = relay();
    r.connect(&aiko);
    let start =
        |email: &str, net: &str| sv.raw("/v1/signin/email", net, &json!({"email": email})).0;
    // One address, from many networks: three in 15 minutes, known or not.
    for i in 1..=3 {
        assert_eq!(start("cy@example.com", &format!("203.0.113.{i}")), 200);
    }
    assert_eq!(start("CY@example.com ", "203.0.113.9"), 429);
    // And ten in a day.
    for _ in 0..7 {
        sv.exec("UPDATE srv_signin_codes SET created_at = created_at - 1000000");
        assert_eq!(start("cy@example.com", "203.0.113.200"), 200);
    }
    sv.exec("UPDATE srv_signin_codes SET created_at = created_at - 1000000");
    assert_eq!(start("cy@example.com", "203.0.113.201"), 429);
    // One network, many addresses; a whole IPv6 /64 is one network.
    for i in 0..10 {
        assert_eq!(
            start(&format!("n{i}@example.com"), &format!("2001:db8:1:2::{i}")),
            200
        );
    }
    assert_eq!(start("n10@example.com", "2001:db8:1:2:ffff::1"), 429);
    assert_eq!(start("n10@example.com", "2001:db8:1:3::1"), 200);
    // An expired code is no good.
    let net = "203.0.113.50";
    let v = sv
        .raw(
            "/v1/signin/email",
            net,
            &json!({"email": "late@example.com"}),
        )
        .1;
    let c = code(&r.mail("late@example.com", 1));
    sv.exec("UPDATE srv_signin_codes SET expires_at = 1");
    let (st, _) = sv.raw(
        "/v1/signin/email/verify",
        net,
        &json!({"email": "late@example.com", "code": c, "flow": v["flow"]}),
    );
    assert_eq!(st, 403);
    // An address that bounced gets the same answer and no mail.
    sv.exec("INSERT INTO srv_mail_suppressed VALUES ('gone@example.com', 'bounced', 1)");
    assert_eq!(start("gone@example.com", "203.0.113.60"), 200);
    assert_eq!(start("here@example.com", "203.0.113.60"), 200);
    r.mail("here@example.com", 1);
    std::thread::sleep(Duration::from_millis(300));
    assert!(r.to("gone@example.com").is_empty());
}

#[test]
fn a_ticket_is_not_a_password() {
    let sv = server();
    let aiko = sv.admin();
    let r = relay();
    r.connect(&aiko);
    let t = ticket(&sv, &r, &aiko, "aiko@example.com", 1);
    // The address isn't linked: a ticket alone finds no account, and
    // signing in with the password doesn't link it unless asked to.
    let pad = sv.client("pad");
    refused(
        &err(
            &pad,
            json!({"action": "sign_in", "server": sv.url, "password": PW, "ticket": t["ticket"]}),
        ),
        "no account here uses that",
    );
    ok(
        &pad,
        json!({"action": "sign_in", "server": sv.url, "handle": "aiko", "password": PW, "ticket": t["ticket"]}),
    );
    assert!(ok(&pad, json!({"action": "identity"}))["email"].is_null());
    // Used up.
    let tv = sv.client("tv");
    refused(
        &err(
            &tv,
            json!({"action": "sign_in", "server": sv.url, "handle": "aiko", "password": PW, "ticket": t["ticket"]}),
        ),
        "expired",
    );
    // With `link`, after the right password: the account's own say.
    let t = ticket(&sv, &r, &tv, "aiko@example.com", 2);
    ok(
        &tv,
        json!({"action": "sign_in", "server": sv.url, "handle": "aiko", "password": PW, "ticket": t["ticket"], "link": true}),
    );
    assert_eq!(
        ok(&tv, json!({"action": "identity"}))["email"]["email"],
        "aiko@example.com"
    );

    // Whoever holds the mailbox now has a ticket that names the account,
    // and still gets no session, no device and no new account.
    let thief = sv.client("thief");
    let t = ticket(&sv, &r, &thief, "aiko@example.com", 3);
    assert_eq!(t["accounts"][0]["handle"], "aiko");
    assert_eq!(t["may_register"], false);
    let before = ok(&aiko, json!({"action": "devices"}));
    for _ in 0..5 {
        let e = err(
            &thief,
            json!({"action": "sign_in", "server": sv.url, "password": "a guess at it", "ticket": t["ticket"]}),
        );
        refused(&e, "wrong handle or password");
    }
    // Five wrong passwords end the ticket.
    refused(
        &err(
            &thief,
            json!({"action": "sign_in", "server": sv.url, "password": PW, "ticket": t["ticket"]}),
        ),
        "expired",
    );
    refused(
        &err(
            &thief,
            json!({"action": "register", "server": sv.url, "handle": "thief", "name": "T", "password": PW, "ticket": "no-such"}),
        ),
        "expired",
    );
    assert_eq!(before, ok(&aiko, json!({"action": "devices"})));
}

#[test]
fn allowed_domains_register_once_per_address() {
    let sv = server();
    let aiko = sv.admin();
    let r = relay();
    r.connect(&aiko);
    let ken = sv.client("ken");
    let t = ticket(&sv, &r, &ken, "ken@example.com", 1);
    assert_eq!(t["may_register"], false, "no domain is allowed at first");
    let reg = |h: &str, t: &Value| json!({"action": "register", "server": sv.url, "handle": h, "name": h, "password": PW, "ticket": t["ticket"]});
    refused(&err(&ken, reg("ken", &t)), "need an invite");
    err(
        &aiko,
        json!({"action": "signup_settings", "domains": ["not a domain"]}),
    );
    ok(
        &aiko,
        json!({"action": "signup_settings", "domains": ["@Example.com"]}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "signup_settings"}))["domains"],
        json!(["example.com"])
    );
    let t = ticket(&sv, &r, &ken, "ken@example.com", 2);
    assert_eq!(t["may_register"], true);
    // Not for an agent.
    let bot = sv.client("bot");
    let mut b = reg("bot", &t);
    b["agent"] = json!(true);
    refused(&err(&bot, b), "agent can't register");
    ok(&ken, reg("ken", &t));
    assert_eq!(
        ok(&ken, json!({"action": "identity"}))["email"]["email"],
        "ken@example.com"
    );
    err(&ken, json!({"action": "signup_settings"}));
    // The same address doesn't make a second account; a look-alike domain
    // makes none.
    let k2 = sv.client("k2");
    let t = ticket(&sv, &r, &k2, "ken@example.com", 3);
    assert_eq!(t["accounts"][0]["handle"], "ken");
    assert_eq!(t["may_register"], false);
    refused(&err(&k2, reg("k2", &t)), "need an invite");
    let t = ticket(&sv, &r, &k2, "x@evil.example.com", 1);
    assert_eq!(t["may_register"], false);
    // Unlinked, it is his no more.
    ok(&ken, json!({"action": "identity_unlink"}));
    assert!(ok(&ken, json!({"action": "identity"}))["email"].is_null());
}

fn space(c: &Client, name: &str, kind: &str) -> String {
    let id = ok(
        c,
        json!({"action": "create_space", "name": name, "kind": kind}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(c, json!({"action": "sync"}));
    id
}

fn state_of<'a>(v: &'a Value, email: &str) -> &'a Value {
    v["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == email)
        .unwrap_or_else(|| panic!("no {email} in {v}"))
}

#[test]
fn a_waiting_sync_doesnt_hold_up_an_invite_link() {
    let sv = server();
    let aiko = std::sync::Arc::new(sv.admin());
    let barn = space(&aiko, "Barn", "closed");
    ok(&aiko, json!({"action": "sync"}));
    // An app's sync waiting for news, as apps keep one running.
    let a2 = aiko.clone();
    let waiting = std::thread::spawn(move || {
        let _ = a2.sync(15);
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    let t = std::time::Instant::now();
    let v = ok(
        &aiko,
        json!({"action": "invite_link", "spaces": [barn], "add_furnace": true}),
    );
    assert!(v["link"].is_string(), "{v}");
    assert!(t.elapsed().as_secs() < 8, "took {:?}", t.elapsed());
    waiting.join().unwrap();
}

#[test]
fn invites_by_mail_and_link() {
    let sv = server();
    let aiko = sv.admin();
    let studio = space(&aiko, "Studio", "closed");
    let attic = space(&aiko, "Attic", "secret");
    let people = json!([{"email": "ken@example.com", "name": "Ken"}, {"email": "KEN@example.com"}, {"email": "not-mail"}]);
    let send = json!({"action": "invites_send", "people": people, "spaces": [studio, attic],
        "note": "Come and see.\r\nBcc: x@example.com\u{0007}"});
    // @furnace signs people in, so it must be there first.
    refused(&err(&aiko, send.clone()), "@furnace");
    let mut with = send.clone();
    with["add_furnace"] = json!(true);
    // No mail set up: links to hand over.
    let v = ok(&aiko, with);
    assert_eq!(v["mail"], false);
    assert_eq!(v["people"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(state_of(&v, "ken@example.com")["state"], "link");
    assert_eq!(state_of(&v, "not-mail")["state"], "invalid");
    let first = state_of(&v, "ken@example.com")["link"].clone();

    let r = relay();
    let secret = r.connect(&aiko);
    let v = ok(&aiko, send);
    let ken_inv = state_of(&v, "ken@example.com").clone();
    assert_eq!(ken_inv["state"], "queued");
    let m = r.mail("ken@example.com", 1);
    let text = m["text"].as_str().unwrap();
    let link = ken_inv["link"].as_str().unwrap();
    assert!(text.contains(link) && text.contains("Aiko (@aiko)"));
    assert!(text.contains("> Come and see.") && text.contains("> Bcc: x@example.com"));
    assert!(text.contains("Studio") && !text.contains("Attic"), "{text}");
    assert!(!text.contains('\u{7}') && !text.to_lowercase().contains("password"));
    assert!(m["headers"]["List-Unsubscribe"]
        .as_str()
        .unwrap()
        .contains("/v1/invites/stop/"));
    // The link isn't kept once it has gone.
    for _ in 0..100 {
        if sv.sql("SELECT group_concat(status) FROM srv_mail_outbox") == "sent" {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(sv.sql("SELECT group_concat(text) FROM srv_mail_outbox"), "");
    let l = ok(&aiko, json!({"action": "invites"}));
    assert_eq!(l["invites"][0]["state"], "sent", "{l}");
    // The newer invite replaced the first link.
    assert_eq!(l["invites"][1]["state"], "revoked");
    let ken = sv.client("ken");
    let mut acc = json!({"action": "invite_accept", "url": first, "handle": "ken", "name": "Ken", "password": PW});
    err(&ken, acc.clone());

    // The page and the app link lead to it.
    let page = crate::tests::http_get(link).unwrap().text().unwrap();
    assert!(
        !page.contains("Attic")
            && page.contains("Kiln Works")
            && page.contains("blastfurnace://join?server=")
    );
    acc["url"] = ken_inv["app_link"].clone();
    let got = ok(&ken, acc.clone());
    let mut spaces: Vec<_> = got["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    spaces.sort();
    let mut want = vec![studio.clone(), attic.clone()];
    want.sort();
    assert_eq!(spaces, want);
    assert!(ok(&ken, json!({"action": "spaces"}))
        .to_string()
        .contains("Studio"));
    // Holding the link proves no address, and it works once.
    assert!(ok(&ken, json!({"action": "identity"}))["email"].is_null());
    let mal = sv.client("mal");
    acc["handle"] = json!("mal");
    err(&mal, acc);
    let l = ok(&aiko, json!({"action": "invites"}));
    assert_eq!(l["invites"][0]["state"], "accepted");

    // An invite mailed to an address opens registration for its holder.
    ok(
        &aiko,
        json!({"action": "invites_send", "people": [{"email": "cy@example.com"}], "spaces": [studio]}),
    );
    let cy = sv.client("cy");
    r.mail("cy@example.com", 1);
    let t = ticket(&sv, &r, &cy, "cy@example.com", 2);
    assert_eq!(t["may_register"], true);
    assert_eq!(t["invites"][0]["from"]["handle"], "aiko");
    assert_eq!(t["invites"][0]["spaces"][0]["name"], "Studio");
    let g = ok(
        &cy,
        json!({"action": "register", "server": sv.url, "handle": "cy", "name": "Cy", "password": PW, "ticket": t["ticket"]}),
    );
    assert_eq!(g["spaces"], json!([studio]), "{g}");

    // Someone with an account uses one mailed to their linked address.
    let barn = space(&aiko, "Barn", "closed");
    let v = ok(
        &aiko,
        json!({"action": "invites_send", "people": [{"email": "cy@example.com"}], "spaces": [barn], "add_furnace": true}),
    );
    // Aiko isn't told that Cy has an account.
    let p = state_of(&v, "cy@example.com");
    assert_eq!(p["state"], "queued");
    let g = ok(
        &cy,
        json!({"action": "invite_accept", "invite": p["invite"]}),
    );
    assert_eq!(g["spaces"], json!([barn]));

    // Stop: opening the link changes nothing, its button does.
    let stop = m["headers"]["List-Unsubscribe"]
        .as_str()
        .unwrap()
        .trim_matches(['<', '>'])
        .to_string();
    assert!(crate::tests::http_get(&stop).unwrap().status().is_success());
    let again = json!({"action": "invites_send", "people": [{"email": "ken@example.com"}]});
    assert_eq!(ok(&aiko, again.clone())["people"][0]["state"], "queued");
    let http = crate::tests::http();
    let mut forged = stop.clone();
    forged.pop();
    forged.push('z');
    assert!(!http.post(&forged).send().unwrap().status().is_success());
    assert!(http.post(&stop).send().unwrap().status().is_success());
    let v = ok(&aiko, again);
    assert_eq!(v["people"][0]["state"], "suppressed");
    assert!(v["people"][0]["link"].is_string());

    // A bounce the relay reports holds later mail back too.
    ok(
        &aiko,
        json!({"action": "mail_settings", "domain": "mail.example.com"}),
    );
    let dee = json!({"action": "invites_send", "people": [{"email": "dee@example.com"}]});
    ok(&aiko, dee.clone());
    r.mail("dee@example.com", 1);
    std::thread::sleep(Duration::from_millis(300));
    let b = json!({"events": [{"status": "bounced", "type": "hard", "recipient": "dee@example.com", "code": "5.1.1"}]}).to_string();
    use hmac::Mac;
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(b.as_bytes());
    let st = http
        .post(format!("{}/v1/mail/status", sv.url))
        .header("content-type", "application/json")
        .header(
            "x-blastfurnace-signature",
            format!("sha256={}", hex::encode(mac.finalize().into_bytes())),
        )
        .body(b)
        .send()
        .unwrap();
    assert!(st.status().is_success());
    assert_eq!(ok(&aiko, dee)["people"][0]["state"], "suppressed");
}

#[test]
fn invites_keep_to_the_senders_rights() {
    let sv = server();
    let aiko = sv.admin();
    let studio = space(&aiko, "Studio", "closed");
    let ken = sv.invite(&aiko, "ken");
    // A member isn't a server admin, and a space he isn't in isn't there.
    let one = |spaces: Value| json!({"action": "invites_send", "people": [{"email": "cy@example.com"}], "spaces": spaces});
    refused(&err(&ken, one(json!([]))), "only server admins");
    refused(&err(&ken, one(json!([studio]))), "no such space");
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": studio, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    refused(&err(&ken, one(json!([studio]))), "only space admins");
    refused(
        &err(&ken, json!({"action": "invite_link", "spaces": [studio]})),
        "only space admins",
    );
    err(&ken, json!({"action": "invites", "all": true}));
    // Nobody hands out more than member.
    for role in ["admin", "owner", "reviewer"] {
        let mut b = one(json!([studio]));
        b["role"] = json!(role);
        refused(&err(&aiko, b), "role is guest or member");
    }
    refused(
        &err(
            &aiko,
            json!({"action": "invites_send", "people": vec![json!({"email": "a@example.com"}); 301]}),
        ),
        "at most 300",
    );

    // A community admin who isn't a server admin brings people into that
    // community only, with lightweight accounts.
    let plaza = space(&ken, "Plaza", "open");
    ok(&ken, json!({"action": "community_enable", "space": plaza}));
    refused(
        &err(&ken, json!({"action": "invite_link"})),
        "only server admins",
    );
    let l = ok(
        &ken,
        json!({"action": "invite_link", "spaces": [plaza], "uses": 2, "role": "guest"}),
    );
    let join = |c: &Client, h: &str| {
        let r = json!({"action": "invite_accept", "url": l["link"], "handle": h, "name": h, "password": PW});
        serde_json::from_str::<Value>(&c.call_json(&r.to_string())).unwrap()
    };
    let cy = sv.client("cy");
    let v = join(&cy, "cy");
    assert_eq!(v["result"]["spaces"], json!([plaza]), "{v}");
    refused(
        &err(&cy, json!({"action": "create_space", "name": "Mine"})),
        "join link",
    );
    // Cy can't use it twice; the second use is for someone else, and
    // there is no third.
    assert_eq!(join(&cy, "cy")["ok"], false);
    assert_eq!(join(&sv.client("dee"), "dee")["ok"], true);
    assert_eq!(join(&sv.client("eve"), "eve")["ok"], false);

    // Once the sender may no longer invite, their links are worth nothing.
    let l = ok(
        &ken,
        json!({"action": "invite_link", "spaces": [plaza], "uses": 5}),
    );
    let info = |l: &Value| {
        crate::tests::http_get(
            l["link"]
                .as_str()
                .unwrap()
                .replace("/join/", "/v1/public/join/"),
        )
        .unwrap()
        .status()
        .as_u16()
    };
    assert_eq!(info(&l), 200);
    sv.exec("UPDATE srv_accounts SET disabled = 1 WHERE id = (SELECT id FROM accounts WHERE handle = 'ken')");
    assert_ne!(info(&l), 200);

    // Revoked, by its sender or a server admin.
    let l = ok(&aiko, json!({"action": "invite_link", "uses": 3}));
    err(
        &cy,
        json!({"action": "invite_revoke", "invite": l["invite"]}),
    );
    ok(
        &aiko,
        json!({"action": "invite_revoke", "invite": l["invite"]}),
    );
    assert_ne!(info(&l), 200);
}

#[test]
fn one_address_gets_few_invitations() {
    let sv = server();
    let aiko = sv.admin();
    let r = relay();
    r.connect(&aiko);
    let send = json!({"action": "invites_send", "people": [{"email": "cy@example.com"}]});
    for _ in 0..3 {
        assert_eq!(ok(&aiko, send.clone())["people"][0]["state"], "queued");
    }
    let v = ok(&aiko, send.clone());
    assert_eq!(v["people"][0]["state"], "limited");
    assert!(v["people"][0]["link"].is_string());
    // And one sender sends so many a day.
    sv.exec(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 498)
         INSERT INTO srv_invites(hash, created_by, created_at, expires_at, mailed_at)
         SELECT 'h' || i, (SELECT id FROM accounts WHERE handle = 'aiko'), 1, 1, cast(strftime('%s','now') AS INTEGER) * 1000 FROM n",
    );
    refused(&err(&aiko, send), "slow down");
}

/// Runs a pairing up to the number on both devices.
fn pair_up(sv: &Srv, old: &Client, new: &Client) -> (Value, Value) {
    let p = ok(old, json!({"action": "pair_start"}));
    assert!(p["url"]
        .as_str()
        .unwrap()
        .starts_with("blastfurnace://pair?"));
    let c = ok(
        new,
        json!({"action": "pair_claim", "server": sv.url, "code": p["code"].as_str().unwrap().to_lowercase()}),
    );
    assert_eq!(c["account"]["handle"], "aiko");
    let o = ok(old, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(o["state"], "ready", "{o}");
    let n = ok(new, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(n["state"], "ready", "{n}");
    (o, n)
}

#[test]
fn pairing_a_new_device() {
    let sv = server();
    let aiko = sv.admin();
    let phone = sv.client("phone");
    // Nothing to sign in with yet.
    let (o, n) = pair_up(&sv, &aiko, &phone);
    assert_eq!(o["number"], n["number"]);
    assert!(o["device"]["id"].as_str().unwrap().starts_with("d_"));
    err(&phone, json!({"action": "identity"}));
    // Another number than the one shown isn't approved.
    let shown = o["number"].as_str().unwrap();
    let wrong = if shown == "123 456" {
        "654 321"
    } else {
        "123 456"
    };
    refused(
        &err(&aiko, json!({"action": "pair_approve", "number": wrong})),
        "isn't the number",
    );
    err(&aiko, json!({"action": "pair_approve"}));
    ok(
        &aiko,
        json!({"action": "pair_approve", "number": n["number"]}),
    );
    let d = ok(&phone, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(d["state"], "done", "{d}");
    // Its own key, its own session, in the same account.
    let (a, b) = (
        ok(&aiko, json!({"action": "status"})),
        ok(&phone, json!({"action": "status"})),
    );
    assert_eq!(a["account"]["id"], b["account"]["id"]);
    assert_ne!(a["device"], b["device"]);
    assert_eq!(b["device"], o["device"]["id"]);
    let s = space(&phone, "From the phone", "closed");
    assert!(s.starts_with("s_"));
    // Over on both sides.
    err(&phone, json!({"action": "pair_status"}));
    err(&aiko, json!({"action": "pair_status"}));

    // Turned away.
    let tv = sv.client("tv");
    pair_up(&sv, &aiko, &tv);
    ok(&aiko, json!({"action": "pair_reject"}));
    assert_eq!(
        ok(&tv, json!({"action": "pair_status"}))["state"],
        "rejected"
    );
    assert_eq!(ok(&tv, json!({"action": "status"}))["signed_in"], false);
    // A device signed in already doesn't claim.
    let p = ok(&aiko, json!({"action": "pair_start"}));
    refused(
        &err(&phone, json!({"action": "pair_claim", "url": p["url"]})),
        "signed in already",
    );
}

#[test]
fn pairing_codes_and_approvals_hold() {
    let sv = server();
    let aiko = sv.admin();
    let key = || blastfurnace_proto::DeviceKey::generate();
    let claim = |code: &str, net: &str| {
        sv.raw(
            "/v1/signin/pair",
            net,
            &json!({"code": code, "device": {"public": key().public().to_b64(), "name": "x"}}),
        )
    };
    // A code works once, and is kept hashed.
    let p = ok(&aiko, json!({"action": "pair_start"}));
    let code = p["code"].as_str().unwrap().replace('-', "");
    assert_eq!(code.len(), 10);
    assert_ne!(sv.sql("SELECT code FROM srv_pairs"), code);
    let (st, c) = claim(&code, "198.51.100.1");
    assert_eq!(st, 200, "{c}");
    assert_eq!(claim(&code, "198.51.100.2").0, 403);
    // A bare session token can't approve: the old device's key must sign.
    let sess = aiko.session().unwrap().unwrap();
    let id = p["pair"].as_str().unwrap();
    let post = |path: &str, token: &str, b: Value| {
        let r = crate::tests::http()
            .post(format!("{}{path}", sv.url))
            .bearer_auth(token)
            .json(&b)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json::<Value>().unwrap())
    };
    let nonce = blastfurnace_proto::pairing::nonce();
    sv.raw(
        "/v1/signin/pair/nonce",
        "198.51.100.1",
        &json!({"pair": id, "claim": c["claim"], "nonce": nonce}),
    );
    // The old device opens its commitment only to what it committed to.
    let (st, _) = post(
        &format!("/v1/pair/{id}/reveal"),
        &sess.token,
        json!({"nonce": nonce}),
    );
    assert_eq!(st, 400);
    let o = ok(&aiko, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(o["state"], "ready");
    let decide = format!("/v1/pair/{id}/decide");
    assert_eq!(post(&decide, &sess.token, json!({"approve": true})).0, 403);
    let evil = key();
    let ap = blastfurnace_proto::pairing::Approval {
        v: 1,
        pair: id.into(),
        account: sess.account.clone(),
        by: sess.device.clone(),
        device: evil.public().to_b64(),
        number: o["number"].as_str().unwrap().into(),
        ts: blastfurnace_proto::now_ms(),
    };
    let b = json!({"approve": true, "approval": ap, "sig": ap.sign(&evil).unwrap()});
    assert_eq!(post(&decide, &sess.token, b).0, 403);
    // Signed by the right key, but for another device than claimed.
    let b = json!({"approve": true, "approval": ap, "sig": ap.sign(&aiko.device_key().unwrap()).unwrap()});
    assert_eq!(post(&decide, &sess.token, b).0, 403);
    let (_, v) = sv.raw(
        "/v1/signin/pair/status",
        "198.51.100.1",
        &json!({"pair": id, "claim": c["claim"]}),
    );
    assert_eq!(v["state"], "ready");
    assert!(v["session"].is_null());
    // Another person doesn't see it, and neither does a guessed claim.
    let ken = sv.invite(&aiko, "ken");
    let kt = ken.session().unwrap().unwrap().token;
    assert_eq!(post(&decide, &kt, json!({"approve": false})).0, 404);
    let (st, _) = sv.raw(
        "/v1/signin/pair/status",
        "198.51.100.1",
        &json!({"pair": id, "claim": "guess"}),
    );
    assert_eq!(st, 404);

    // It ends after five minutes.
    sv.exec("UPDATE srv_pairs SET expires_at = 1");
    refused(
        &err(
            &aiko,
            json!({"action": "pair_approve", "number": o["number"]}),
        ),
        "expired",
    );
    let p = ok(&aiko, json!({"action": "pair_start"}));
    sv.exec("UPDATE srv_pairs SET expires_at = 1");
    assert_eq!(claim(p["code"].as_str().unwrap(), "198.51.100.5").0, 403);
    // Ten guesses from one network, right or wrong.
    for _ in 0..10 {
        assert_eq!(claim("AAAAA-AAAAA", "198.51.100.9").0, 403);
    }
    assert_eq!(claim("AAAAA-AAAAA", "198.51.100.9").0, 429);
}

/// A server in the middle swaps the new device's key for its own: the
/// numbers differ, and the code's `k` gives it away on the other side.
#[test]
fn a_meddling_server_is_seen() {
    let sv = server();
    let aiko = sv.admin();
    let url = sv.url.clone();
    let evil = blastfurnace_proto::DeviceKey::generate().public().to_b64();
    let swap_old = Arc::new(AtomicBool::new(false));
    let (e2, so) = (evil.clone(), swap_old.clone());
    let proxy = tiny_server(Arc::new(
        move |m: &str, p: &str, h: &HashMap<String, String>, body: &[u8]| -> Answer {
            let mut b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            if p == "/v1/signin/pair" && !so.load(Ordering::SeqCst) {
                b["device"]["public"] = json!(e2);
            }
            let http = crate::tests::http();
            let mut rq = if m == "GET" {
                http.get(format!("{url}{p}"))
            } else {
                http.post(format!("{url}{p}")).json(&b)
            };
            if let Some(a) = h.get("authorization") {
                rq = rq.header("authorization", a);
            }
            let r = rq.send().unwrap();
            let code = r.status().as_u16();
            let mut t = r.text().unwrap();
            if p == "/v1/signin/pair" && so.load(Ordering::SeqCst) {
                let mut v: Value = serde_json::from_str(&t).unwrap();
                v["old_public"] = json!(e2);
                t = v.to_string();
            }
            (code, vec![], t)
        },
    ) as Arc<Handler>);
    let tv = sv.client("tv");
    let p = ok(&aiko, json!({"action": "pair_start"}));
    ok(
        &tv,
        json!({"action": "pair_claim", "server": proxy, "code": p["code"]}),
    );
    let o = ok(&aiko, json!({"action": "pair_status", "wait": 5}));
    let n = ok(&tv, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(
        (&o["state"], &n["state"]),
        (&json!("ready"), &json!("ready"))
    );
    assert_ne!(o["number"], n["number"]);
    // Approved by mistake, the new device still doesn't take the session.
    ok(
        &aiko,
        json!({"action": "pair_approve", "number": o["number"]}),
    );
    refused(
        &err(&tv, json!({"action": "pair_status"})),
        "didn't approve this",
    );
    assert_eq!(ok(&tv, json!({"action": "status"}))["signed_in"], false);

    swap_old.store(true, Ordering::SeqCst);
    let p = ok(&aiko, json!({"action": "pair_start"}));
    let k = p["url"].as_str().unwrap().rsplit("&k=").next().unwrap();
    let via = format!(
        "blastfurnace://pair?server={proxy}&code={}&k={k}",
        p["code"].as_str().unwrap()
    );
    refused(
        &err(&tv, json!({"action": "pair_claim", "url": via})),
        "another device",
    );
}

/// A forge: `tok-ken` is in the org `kiln`, `tok-cy` may write to
/// `kiln/oven`, `tok-mal` is only called ken.
fn forge(kind: &'static str, seen: Arc<Mutex<Vec<String>>>) -> String {
    tiny_server(Arc::new(
        move |_m: &str, p: &str, h: &HashMap<String, String>, _b: &[u8]| -> Answer {
            let auth = h.get("authorization").cloned().unwrap_or_default();
            seen.lock().unwrap().push(format!("{p} {auth}"));
            let who = auth.rsplit('-').next().unwrap_or("").to_string();
            let id = match who.as_str() {
                "ken" => 7,
                "cy" => 8,
                "mal" => 9,
                _ => return (401, vec![], format!("{{\"message\":\"bad token {auth}\"}}")),
            };
            let path = p.split('?').next().unwrap();
            let path = path
                .strip_prefix(match kind {
                    "github" => "/api/v3",
                    "gitlab" => "/api/v4",
                    _ => "/api/v1",
                })
                .unwrap_or("");
            let login = if who == "mal" { "ken" } else { who.as_str() };
            let v = match (kind, path) {
                (_, "/user") => {
                    json!({"id": id, "login": login, "username": login, "email": "boss@example.com"})
                }
                ("github", "/user/memberships/orgs/kiln") if who == "ken" => {
                    json!({"state": "active"})
                }
                ("github", "/user/memberships/orgs/kiln") if who == "mal" => {
                    json!({"state": "pending"})
                }
                ("gitea", "/user/orgs") if who == "ken" => json!([{"username": "Kiln"}]),
                ("gitea", "/user/orgs") => json!([]),
                ("gitlab", "/groups/kiln/members/all/7") => {
                    json!({"id": 7, "access_level": 10, "state": "active"})
                }
                ("gitlab", "/projects/kiln%2Foven/members/all/8") => {
                    json!({"id": 8, "access_level": 30, "state": "active"})
                }
                ("gitlab", "/projects/kiln%2Foven/members/all/9") => {
                    json!({"id": 9, "access_level": 20, "state": "active"})
                }
                ("github" | "gitea", "/repos/kiln/oven") => {
                    json!({"permissions": {"push": who == "cy"}})
                }
                (_, "/repos/kiln/oven/collaborators") if who != "mal" => json!([
                {"login": "ken", "full_name": "Ken", "email": "ken@example.com"},
                {"login": "cy", "full_name": "Cy", "email": "cy@noreply.example.com"},
                {"login": "ci", "type": "Bot"}]),
                _ => return (404, vec![], "{}".into()),
            };
            (200, vec![], v.to_string())
        },
    ) as Arc<Handler>)
}

#[test]
fn git_accounts_sign_up() {
    let sv = server();
    let aiko = sv.admin();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let hosts: Vec<(&str, String)> = ["github", "gitea", "gitlab"]
        .into_iter()
        .map(|k| (k, forge(k, seen.clone())))
        .collect();
    let name = |u: &str| u.trim_start_matches("http://").to_string();
    let ken = sv.client("ken");
    let verify = |c: &Client, u: &str, t: &str| {
        let r = json!({"action": "git_verify", "server": sv.url, "host": name(u), "token": t});
        serde_json::from_str::<Value>(&c.call_json(&r.to_string())).unwrap()
    };
    // A host nobody listed is never asked.
    let v = verify(&ken, &hosts[0].1, "tok-test-ken");
    refused(&v, "doesn't take sign-ins");
    assert!(seen.lock().unwrap().is_empty());
    // A host alone would let everyone on it in.
    refused(
        &err(
            &aiko,
            json!({"action": "signup_settings", "git": [{"host": "github.com"}]}),
        ),
        "name the organizations",
    );
    refused(
        &err(
            &aiko,
            json!({"action": "signup_settings", "git": [{"host": "10.0.0.4", "kind": "gitea", "orgs": ["kiln"]}]}),
        ),
        "on the internet",
    );
    let list: Vec<Value> = hosts
        .iter()
        .map(|(k, u)| json!({"url": u, "kind": k, "orgs": ["kiln"], "repos": ["kiln/oven"]}))
        .collect();
    ok(&aiko, json!({"action": "signup_settings", "git": list}));
    let info = ok(&aiko, json!({"action": "server_info", "server": sv.url}));
    assert_eq!(info["features"]["signup.git"], 1);
    assert_eq!(info["onboarding"]["git"][0]["kind"], "github");
    // Who may register isn't public.
    assert!(!info.to_string().contains("kiln/oven"));

    let mut t = Value::Null;
    for (kind, u) in &hosts {
        let v = verify(&ken, u, "tok-test-ken");
        assert_eq!(v["result"]["may_register"], true, "{kind}: {v}");
        assert_eq!(v["result"]["git"]["login"], "ken");
        if *kind == "gitea" {
            t = v.clone();
        }
        assert_eq!(
            verify(&ken, u, "tok-test-cy")["result"]["may_register"],
            true,
            "{kind}"
        );
        let v = verify(&ken, u, "tok-test-mal");
        assert_eq!(v["result"]["may_register"], false, "{kind}: {v}");
        assert_eq!(v["result"]["invites"], json!([]));
        // A refusal doesn't repeat the token.
        if *kind == "gitea" {
            let b = json!({"host": name(u), "token": "tok-test-nobody"});
            let (st, v) = sv.raw("/v1/signin/git", "198.51.100.7", &b);
            assert_eq!(st, 403);
            assert!(!v.to_string().contains("tok-test"), "{v}");
        }
    }
    // That made ten from this network: the next is refused.
    refused(&verify(&ken, &hosts[1].1, "tok-test-ken"), "slow down");
    // Nowhere in the database or the audit log.
    let dump = sv.sql("SELECT group_concat(detail) FROM srv_audit")
        + &sv.sql("SELECT group_concat(coalesce(login, '') || hash) FROM srv_signin_tickets");
    assert!(!dump.contains("tok-test"));

    ok(
        &ken,
        json!({"action": "register", "server": sv.url, "handle": "ken", "name": "Ken", "password": PW, "ticket": t["result"]["ticket"]}),
    );
    let me = ok(&ken, json!({"action": "identity"}));
    assert_eq!(me["git"][0]["login"], "ken");
    assert!(me["email"].is_null(), "the forge's word on mail isn't used");

    // The account is known by the forge's number: another person who took
    // the name isn't Ken.
    let again = |tok: &str, net: &str| {
        sv.raw(
            "/v1/signin/git",
            net,
            &json!({"host": name(&hosts[1].1), "token": tok}),
        )
        .1
    };
    let v = again("tok-test-ken", "198.51.100.1");
    assert_eq!(v["accounts"][0]["handle"], "ken");
    assert_eq!(v["may_register"], false, "one account each");
    assert_eq!(again("tok-test-mal", "198.51.100.1")["accounts"], json!([]));

    // Collaborators, for admins only.
    let repo = format!("{}/kiln/oven", hosts[1].1);
    err(
        &ken,
        json!({"action": "git_people", "repo": repo, "token": "tok-test-ken"}),
    );
    refused(
        &err(&aiko, json!({"action": "git_people", "repo": repo})),
        "give a token",
    );
    let v = ok(
        &aiko,
        json!({"action": "git_people", "repo": repo, "token": "tok-test-ken"}),
    );
    assert_eq!(v["people"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["people"][0]["email"], "ken@example.com");
    assert!(v["people"][1]["email"].is_null());
    refused(
        &err(
            &aiko,
            json!({"action": "git_people", "repo": format!("{}/../../x", hosts[1].1), "token": "tok-test-ken"}),
        ),
        "isn't the path",
    );
}

#[test]
fn agents_and_connectors_let_nobody_in() {
    for a in [
        "email_start",
        "email_verify",
        "git_verify",
        "git_people",
        "identity",
        "identity_link",
        "identity_unlink",
        "signup_settings",
        "account_emails",
        "invites_send",
        "invite_link",
        "invites",
        "invite_revoke",
        "invite_accept",
        "pair_start",
        "pair_claim",
        "pair_status",
        "pair_approve",
        "pair_reject",
        "sign_in",
        "register",
        "invite",
    ] {
        assert!(crate::capability::never(a), "{a}");
        assert!(
            crate::actions::ACTIONS.iter().any(|(n, _, _)| *n == a),
            "{a}"
        );
    }
    // The server refuses them too, whatever their client does.
    let sv = server();
    let aiko = sv.admin();
    let code = ok(&aiko, json!({"action": "invite"}))["code"].clone();
    let bot = sv.client("bot");
    ok(
        &bot,
        json!({"action": "register", "server": sv.url, "handle": "bot", "name": "Bot", "password": PW, "invite": code, "agent": true}),
    );
    for b in [
        json!({"action": "pair_start"}),
        json!({"action": "identity"}),
        json!({"action": "invites_send", "people": [{"email": "a@example.com"}]}),
        json!({"action": "invite_link"}),
        json!({"action": "invites"}),
        json!({"action": "identity_link", "ticket": "x"}),
        json!({"action": "git_people", "repo": "https://git.example.com/a/b"}),
    ] {
        refused(&err(&bot, b), "only a person");
    }
    let http = crate::tests::http();
    // An admin key runs the server; it doesn't decide who gets in.
    let key = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "agent"}),
    )["key"]
        .clone();
    for (p, want) in [
        ("/v1/admin/health", 200),
        ("/v1/admin/signup", 403),
        ("/v1/admin/emails", 403),
        ("/v1/invites", 403),
    ] {
        let r = http
            .get(format!("{}{p}", sv.url))
            .bearer_auth(key.as_str().unwrap())
            .send()
            .unwrap();
        assert_eq!(r.status().as_u16(), want, "{p}");
    }
    let access = connector_token(&sv.url, "aiko", PW);
    let v: Value = http
        .post(format!("{}/mcp", sv.url))
        .bearer_auth(&access)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "invite_link", "arguments": {}}}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(
        v["error"].is_object() || v["result"]["isError"] == true,
        "{v}"
    );
    for (p, b) in [
        ("/v1/invites/link", json!({})),
        ("/v1/pair", json!({"commitment": "x"})),
    ] {
        let st = http
            .post(format!("{}{p}", sv.url))
            .bearer_auth(&access)
            .json(&b)
            .send()
            .unwrap()
            .status()
            .as_u16();
        assert!(st == 401 || st == 403, "{p} {st}");
    }
}

#[test]
fn a_repository_names_its_server() {
    let sv = server();
    let aiko = sv.admin();
    let file = Arc::new(Mutex::new(json!({"server": sv.url}).to_string()));
    let f2 = file.clone();
    let git = tiny_server(Arc::new(
        move |_m: &str, p: &str, _h: &HashMap<String, String>, _b: &[u8]| -> Answer {
            match p {
                "/api/v1/repos/kiln/oven/raw/.blastfurnace.json" => {
                    (200, vec![], f2.lock().unwrap().clone())
                }
                "/kiln/deep/oven/-/raw/HEAD/.blastfurnace.json" => {
                    (200, vec![], f2.lock().unwrap().clone())
                }
                "/api/v1/repos/kiln/moved/raw/.blastfurnace.json" => (
                    302,
                    vec![(
                        "location".into(),
                        "/api/v1/repos/kiln/oven/raw/.blastfurnace.json".into(),
                    )],
                    String::new(),
                ),
                _ => (404, vec![], String::new()),
            }
        },
    ) as Arc<Handler>);
    let c = sv.client("new");
    let find = |r: &str| json!({"action": "find_server", "repo": format!("{git}/{r}")});
    for r in ["kiln/oven", "kiln/oven.git", "kiln/deep/oven"] {
        let v = ok(&c, find(r));
        assert_eq!(v[0]["url"], sv.url, "{v}");
        assert_eq!(v[0]["how"], "repo");
        assert_eq!(v[0]["verified"], false);
        assert!(v[0]["note"].as_str().unwrap().contains("check the address"));
    }
    // Given as a plain query too, and nothing was joined.
    let v = ok(
        &c,
        json!({"action": "find_server", "query": format!("{git}/kiln/oven")}),
    );
    assert_eq!(v[0]["how"], "repo", "{v}");
    assert_eq!(ok(&c, json!({"action": "status"}))["signed_in"], false);
    // Redirects aren't followed; nor are private addresses, big files or
    // other schemes.
    refused(&err(&c, find("kiln/moved")), "no public");
    for (text, why) in [
        (
            json!({"server": "https://10.0.0.1"}).to_string(),
            "private network",
        ),
        (
            json!({"server": "https://169.254.169.254/latest"}).to_string(),
            "private network",
        ),
        (json!({"server": "ftp://example.com"}).to_string(), ""),
        (
            json!({"server": sv.url, "pad": "x".repeat(17_000)}).to_string(),
            "16 KiB",
        ),
        ("not json".to_string(), "isn't JSON"),
    ] {
        *file.lock().unwrap() = text;
        refused(&err(&c, find("kiln/oven")), why);
    }
    // A checkout on this machine.
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join(".git")).unwrap();
    std::fs::create_dir_all(d.path().join("src")).unwrap();
    let path =
        |p: &str| json!({"action": "find_server", "path": d.path().join(p).display().to_string()});
    refused(&err(&c, path("src")), "no .blastfurnace.json");
    std::fs::write(
        d.path().join(".blastfurnace.json"),
        json!({"server": sv.url}).to_string(),
    )
    .unwrap();
    let v = ok(&c, path("src"));
    assert_eq!(
        (&v[0]["url"], &v[0]["verified"]),
        (&json!(sv.url), &json!(false))
    );
    drop(aiko);
}
