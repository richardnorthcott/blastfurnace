// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Weld end to end: a Blastfurnace company's space welded with a channel
//! in another company's Slack workspace, through a gateway on a second
//! server (and, in the second test, directly through the company's own
//! Slack app). Slack's Web API is a stand-in on a loopback port.

use blastfurnace_client::Client;
use blastfurnace_proto::{httpsig, DeviceKey};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The made-up signing secret the repository's secret scan allows in tests.
const SIGNING: &str = "s3cr3tSigningSecret0123456789ab";
const CHANNEL: &str = "C0123ABCDE";

struct Node {
    url: String,
    _rt: tokio::runtime::Runtime,
}

fn start(dir: &Path) -> Node {
    let store = blastfurnace_engine::Store::open(&dir.join("server.db"), &[9u8; 32]).unwrap();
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
        .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    note_setup(&srv, &format!("http://127.0.0.1:{port}"));
    rt.spawn(async move {
        let _ = blastfurnace_server::serve(srv, listener, None).await;
    });
    Node {
        url: format!("http://127.0.0.1:{port}"),
        _rt: rt,
    }
}

fn client(dir: &Path, name: &str) -> Client {
    Client::open(&dir.join(name), &[3u8; 32]).unwrap()
}

/// The setup tokens of the servers this test starts, by URL: the first
/// registration on each uses it and becomes the server admin
/// (`blastfurnace_server::setup`).
fn setup_tokens() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static T: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

fn note_setup(srv: &blastfurnace_server::Shared, url: &str) {
    let t = srv
        .with_store(|s| blastfurnace_server::setup::issue_at(s, blastfurnace_proto::now_ms()))
        .unwrap();
    setup_tokens().lock().unwrap().insert(url.to_string(), t);
}

fn call(c: &Client, mut req: Value) -> Value {
    if req["action"] == "register" && req.get("setup_token").is_none() {
        let url = req["server"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        if let Some(t) = setup_tokens().lock().unwrap().get(&url) {
            req["setup_token"] = Value::from(t.as_str());
        }
    }
    serde_json::from_str(&c.call_json(&req.to_string())).unwrap()
}

fn ok(c: &Client, req: Value) -> Value {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

fn err(c: &Client, req: Value) -> String {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], false, "{req} -> {out}");
    format!(
        "{}: {}",
        out["code"].as_str().unwrap_or(""),
        out["error"].as_str().unwrap_or("")
    )
}

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("timed out waiting for {what}");
}

fn now_s() -> i64 {
    blastfurnace_proto::now_ms() / 1000
}

// MARK: Slack, stood in for

type Seen = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

fn form(body: &[u8]) -> HashMap<String, String> {
    let dec = |s: &str| {
        let b = s.as_bytes();
        let mut out = vec![];
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(if b[i] == b'+' { b' ' } else { b[i] });
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    };
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (dec(k), dec(v)))
        .collect()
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

/// A Slack Web API that remembers every call; `free` says whether
/// team.info reports the free plan.
fn slack(seen: Seen, client_secret: String, free: bool) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api", listener.local_addr().unwrap());
    let next = Arc::new(Mutex::new(100u64));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (seen, next, secret) = (seen.clone(), next.clone(), client_secret.clone());
            std::thread::spawn(move || {
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let mut headers = HashMap::new();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let f = form(&body);
                let method = path.trim_start_matches("/api/").to_string();
                seen.lock().unwrap().push((method.clone(), f.clone()));
                let authed =
                    headers.get("authorization").map(String::as_str) == Some("Bearer xoxb-test-1");
                let out = match method.as_str() {
                    "oauth.v2.access"
                        if f.get("client_secret") == Some(&secret)
                            && f.get("code").map(String::as_str) == Some("c-1") =>
                    {
                        json!({"ok": true, "access_token": "xoxb-test-1", "token_type": "bot",
                            "bot_user_id": "UBOT", "team": {"id": "T1", "name": "Acme"},
                            "authed_user": {"id": "UADMIN"}})
                    }
                    "oauth.v2.access" => json!({"ok": false, "error": "invalid_code"}),
                    _ if !authed => json!({"ok": false, "error": "not_authed"}),
                    "auth.test" => json!({"ok": true, "team_id": "T1", "team": "Acme",
                        "url": "https://acme.slack.com/", "user_id": "UBOT", "bot_id": "BBOT"}),
                    "team.info" => json!({"ok": true, "team": {"id": "T1", "name": "Acme",
                        "domain": "acme", "plan": if free { "" } else { "std" }}}),
                    "users.info" => {
                        let (name, admin) = match f["user"].as_str() {
                            "UADMIN" => ("Sam", true),
                            "U1" => ("Mia", false),
                            _ => ("Someone", false),
                        };
                        json!({"ok": true, "user": {"id": f["user"], "name": name.to_lowercase(),
                            "is_admin": admin, "profile": {"display_name": name}}})
                    }
                    "conversations.info" => json!({"ok": true, "channel": {"id": f["channel"],
                        "name": "launch", "is_member": false, "is_private": false}}),
                    "conversations.join"
                    | "conversations.leave"
                    | "chat.update"
                    | "chat.delete" => {
                        json!({"ok": true})
                    }
                    "chat.postMessage" => {
                        let mut n = next.lock().unwrap();
                        *n += 1;
                        json!({"ok": true, "channel": f["channel"], "ts": format!("{}.{:06}", now_s(), *n)})
                    }
                    _ => json!({"ok": false, "error": "unknown_method"}),
                };
                // The answer is also remembered, for the ts of what we sent.
                if method == "chat.postMessage" {
                    let mut s = seen.lock().unwrap();
                    let last = s.last_mut().unwrap();
                    last.1
                        .insert("_ts".into(), out["ts"].as_str().unwrap().into());
                }
                let out = out.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
            });
        }
    });
    base
}

fn calls(seen: &Seen, method: &str) -> Vec<HashMap<String, String>> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, f)| f.clone())
        .collect()
}

/// Waits for a call to Slack matching `f`.
fn sent(
    seen: &Seen,
    method: &str,
    f: impl Fn(&HashMap<String, String>) -> bool,
) -> HashMap<String, String> {
    let mut found = None;
    wait(&format!("{method} to Slack"), || {
        found = calls(seen, method).into_iter().find(|c| f(c));
        found.is_some()
    });
    found.unwrap()
}

fn slack_sig(secret: &str, ts: &str, body: &str) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("v0:{ts}:{body}").as_bytes());
    format!("v0={}", hex::encode(mac.finalize().into_bytes()))
}

/// Signed deliveries from Slack to the gateway.
struct Slack {
    url: String,
    http: reqwest::blocking::Client,
}

impl Slack {
    fn post(&self, path: &str, body: &str, ctype: &str, secret: &str) -> (u16, Value) {
        let ts = now_s().to_string();
        let sig = slack_sig(secret, &ts, body);
        let r = self
            .http
            .post(format!("{}{path}", self.url))
            .header("content-type", ctype)
            .header("x-slack-request-timestamp", ts)
            .header("x-slack-signature", sig)
            .body(body.to_string())
            .send()
            .unwrap();
        let code = r.status().as_u16();
        (code, r.json().unwrap_or_default())
    }

    fn event(&self, id: &str, ev: Value) -> u16 {
        let body = json!({"type": "event_callback", "team_id": "T1", "api_app_id": "A1",
            "event_id": id, "event_time": now_s(), "event": ev});
        self.post(
            "/v1/weld/slack/events",
            &body.to_string(),
            "application/json",
            SIGNING,
        )
        .0
    }

    fn message(&self, id: &str, user: &str, text: &str, ts: &str, thread: Option<&str>) -> u16 {
        let mut ev = json!({"type": "message", "channel": CHANNEL, "user": user, "text": text,
            "ts": ts, "channel_type": "channel"});
        if let Some(t) = thread {
            ev["thread_ts"] = json!(t);
        }
        self.event(id, ev)
    }

    /// `/weld <text>` as `user`; answers Slack's ephemeral reply text.
    fn command(&self, user: &str, text: &str) -> String {
        let body = format!(
            "team_id=T1&team_domain=acme&channel_id={CHANNEL}&channel_name=launch&user_id={user}&command=%2Fweld&text={}",
            enc(text)
        );
        let (code, v) = self.post(
            "/v1/weld/slack/commands",
            &body,
            "application/x-www-form-urlencoded",
            SIGNING,
        );
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["response_type"], "ephemeral");
        v["text"].as_str().unwrap().to_string()
    }
}

fn ts_ago(days: i64, n: u32) -> String {
    format!("{}.{:06}", now_s() - days * 86_400, n)
}

/// The space's posts that came from Slack.
fn welded_posts(c: &Client, space: &str) -> Vec<Value> {
    let _ = call(c, json!({"action": "sync"}));
    ok(c, json!({"action": "feed", "space": space, "limit": 100}))
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["card"]["kind"] == "weld_message" && p["deleted"] != true)
        .cloned()
        .collect()
}

fn has_post(c: &Client, space: &str, title: &str) -> bool {
    welded_posts(c, space).iter().any(|p| p["title"] == title)
}

fn runtime_secret() -> String {
    (0..32)
        .map(|i| char::from(b'a' + (i * 7 % 26) as u8))
        .collect()
}

#[test]
fn a_company_welds_a_space_with_another_companys_slack() {
    let dg = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let dc = tempfile::tempdir().unwrap();
    let gw = start(dg.path());
    let co = start(db.path());
    let (ug, ub) = (gw.url.clone(), co.url.clone());
    let seen: Seen = Arc::default();
    let client_secret = runtime_secret();
    let api = slack(seen.clone(), client_secret.clone(), true);

    // The gateway's operator, and the company's admin and a colleague.
    let op = client(dc.path(), "op");
    let ken = client(dc.path(), "ken");
    let mika = client(dc.path(), "mika");
    ok(
        &op,
        json!({"action": "register", "server": ug, "handle": "op", "name": "Operator", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": ub, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    ok(
        &mika,
        json!({"action": "register", "server": ub, "handle": "mika", "name": "Mika", "password": "yet another password"}),
    );
    // Both servers prove who they are with federation keys.
    ok(
        &op,
        json!({"action": "federation_settings", "enabled": true, "domain": "gw.test", "url": ug, "hosts": {"beta.test": ub}}),
    );
    ok(
        &ken,
        json!({"action": "federation_settings", "enabled": true, "domain": "beta.test", "url": ub, "hosts": {"gw.test": ug}}),
    );

    // The operator runs a gateway with its Slack app.
    let e = err(&mika, json!({"action": "weld_gateway"}));
    assert!(e.contains("forbidden"), "{e}");
    let e = err(&op, json!({"action": "weld_gateway", "enabled": true}));
    assert!(e.contains("signing_secret"), "{e}");
    let g = ok(
        &op,
        json!({"action": "weld_gateway", "enabled": true, "product": "Blastfurnace",
            "app_name": "Blastfurnace Weld", "client_id": "123.456",
            "client_secret": client_secret, "signing_secret": SIGNING, "api": api}),
    );
    assert_eq!(g["enabled"], true);
    assert!(!g.to_string().contains(SIGNING) && !g.to_string().contains(&client_secret));
    assert_eq!(
        g["manifest"]["features"]["slash_commands"][0]["command"],
        "/weld"
    );
    assert_eq!(
        g["manifest"]["settings"]["event_subscriptions"]["request_url"],
        format!("{ug}/v1/weld/slack/events")
    );
    let wk: Value = reqwest::blocking::get(format!("{ug}/.well-known/blastfurnace"))
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(wk["weld"]["gateway"], true);
    assert!(wk["features"]["weld"].is_number());

    // Acme's Slack admin installs the app (OAuth).
    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let r = http
        .get(format!("{ug}/v1/weld/slack/install"))
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 303);
    let to = r.headers()["location"].to_str().unwrap().to_string();
    assert!(to.starts_with("https://slack.com/oauth/v2/authorize?client_id=123.456"));
    let state = to.split("state=").nth(1).unwrap().to_string();
    let bad = http
        .get(format!("{ug}/v1/weld/slack/oauth?code=c-1&state=st_forged"))
        .send()
        .unwrap();
    assert_eq!(bad.status().as_u16(), 400);
    let r = http
        .get(format!("{ug}/v1/weld/slack/oauth?code=c-1&state={state}"))
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.text().unwrap().contains("installed in Acme"));
    let g = ok(&op, json!({"action": "weld_gateway"}));
    assert_eq!(g["installs"][0]["team"], "T1");
    assert_eq!(g["installs"][0]["plan"], "free");
    assert!(!g.to_string().contains("xoxb-"));

    // Ken (Beta's server admin) makes an invite for a space.
    let space = ok(
        &ken,
        json!({"action": "create_space", "name": "Launch with Acme", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &ken,
        json!({"action": "add_member", "space": space, "handle": "mika"}),
    );
    err(
        &mika,
        json!({"action": "weld_invite", "space": space, "gateway": "gw.test"}),
    );
    err(
        &ken,
        json!({"action": "weld_invite", "space": space, "gateway": "nowhere.test"}),
    );
    let inv = ok(
        &ken,
        json!({"action": "weld_invite", "space": space, "gateway": "gw.test", "company_name": "Beta Corp"}),
    );
    let link = inv["link"].as_str().unwrap().to_string();
    let code = inv["code"].as_str().unwrap().to_string();
    assert!(code.starts_with("weld-"), "{inv}");
    assert_eq!(inv["app_name"], "Blastfurnace Weld");

    // In Slack: only an admin may weld, and only with the right code.
    let s = Slack {
        url: ug.clone(),
        http: reqwest::blocking::Client::new(),
    };
    assert!(s.command("UADMIN", "help").contains("/weld connect"));
    assert!(s
        .command("U1", &format!("connect {code}"))
        .contains("Only a workspace admin"));
    assert!(s
        .command("UADMIN", "connect weld-AAAA-BBBB-CCCC")
        .contains("didn't work"));
    let said = s.command("UADMIN", &format!("connect {code}"));
    assert!(
        said.contains("Approved on this side")
            && said.contains("Beta Corp")
            && said.contains("beta.test")
            && said.contains("Launch with Acme"),
        "{said}"
    );
    assert!(!calls(&seen, "conversations.join").is_empty());
    // The code is single use.
    assert!(s
        .command("UADMIN", &format!("connect {code}"))
        .contains("already welded"));

    // Ken sees who approved on the Slack side, and the same code.
    assert!(err(&mika, json!({"action": "weld_requests"})).contains("forbidden"));
    let reqs = ok(&ken, json!({"action": "weld_requests"}));
    let r = &reqs["requests"][0];
    assert_eq!(r["id"], link.as_str());
    assert_eq!(r["team_name"], "Acme");
    assert_eq!(r["team_domain"], "acme.slack.com");
    assert_eq!(r["channel_name"], "launch");
    assert_eq!(r["approved_by"], "Sam");
    assert_eq!(r["plan"], "free");
    let vcode = r["code"].as_str().unwrap();
    assert!(said.contains(vcode), "{said} / {vcode}");

    // Nothing flows before both approve.
    s.message("Ev0", "U1", "Too early", &ts_ago(0, 1), None);

    let acc = ok(
        &ken,
        json!({"action": "weld_accept", "request": link, "retention_days": 365}),
    );
    assert_eq!(acc["state"], "active");
    assert_eq!(acc["keep_days"], 90, "{acc}");
    assert_eq!(acc["ai"], "local_only");
    // The notice in the channel.
    let notice = sent(&seen, "chat.postMessage", |f| {
        f["text"].contains("now welded")
    });
    assert_eq!(notice["channel"], CHANNEL);
    assert!(
        notice["text"].contains("Beta Corp") && notice["text"].contains("90 days"),
        "{notice:?}"
    );

    // A Slack message becomes a post; a thread reply a comment on it.
    let root = ts_ago(0, 2);
    assert_eq!(
        s.message("Ev1", "U1", "Launch *plan* is ready", &root, None),
        200
    );
    s.message("Ev1", "U1", "Launch *plan* is ready", &root, None); // Slack's retry
    s.message(
        "Ev2",
        "U1",
        "Details in the doc",
        &ts_ago(0, 3),
        Some(&root),
    );
    wait("the Slack post at Beta", || {
        has_post(&mika, &space, "Launch plan is ready")
    });
    let posts = welded_posts(&mika, &space);
    assert_eq!(posts.len(), 1, "{posts:?}");
    let p = &posts[0];
    assert_eq!(
        p["card"]["fields"],
        json!([{"label": "Source", "value": "Slack"}, {"label": "Workspace", "value": "Acme"},
            {"label": "Channel", "value": "#launch"}, {"label": "From", "value": "Mia (Acme)"},
            {"label": "Link", "value": format!("https://acme.slack.com/archives/{CHANNEL}/p{}", root.replace('.', ""))}])
    );
    assert!(p["card"].get("actions").is_none());
    let post = p["id"].as_str().unwrap().to_string();
    wait("the Slack reply at Beta", || {
        let _ = call(&mika, json!({"action": "sync"}));
        let t = ok(&mika, json!({"action": "tree", "post": post}));
        t["comments"].as_array().unwrap().len() == 1
    });

    // Mika answers in the space: it arrives in the thread, from the app,
    // labelled with her name, company and "via".
    ok(
        &mika,
        json!({"action": "comment", "post": post, "body": "Looks **good**"}),
    );
    let reply = sent(&seen, "chat.postMessage", |f| {
        f.get("thread_ts") == Some(&root)
    });
    assert_eq!(
        reply["text"],
        "*Mika* · Beta Corp · _via Blastfurnace_\nLooks *good*"
    );
    assert!(!reply.contains_key("username") && !reply.contains_key("icon_url"));
    // Slack tells the gateway about the app's own message: not filed again.
    s.event(
        "Ev3",
        json!({"type": "message", "subtype": "bot_message", "channel": CHANNEL, "bot_id": "BBOT",
            "text": reply["text"], "ts": reply["_ts"], "thread_ts": root, "channel_type": "channel"}),
    );
    // A post of Mika's goes to the channel as a new message.
    ok(
        &mika,
        json!({"action": "post", "space": space, "title": "Our side", "body": "Ready when you are"}),
    );
    let out = sent(&seen, "chat.postMessage", |f| {
        f["text"].contains("Our side")
    });
    assert!(!out.contains_key("thread_ts"));
    assert!(out["text"].starts_with("*Mika* · Beta Corp · _via Blastfurnace_\n*Our side*"));
    // Mika's comment and post are hers; nothing came back as a Slack post.
    let t = ok(&mika, json!({"action": "tree", "post": post}));
    assert_eq!(t["comments"].as_array().unwrap().len(), 2, "{t}");
    assert_eq!(welded_posts(&mika, &space).len(), 1);

    // Slack's free plan: nothing older than 90 days, whatever the retention.
    s.message("Ev4", "U1", "From long ago", &ts_ago(100, 4), None);
    s.message("Ev5", "U1", "From last quarter", &ts_ago(80, 5), None);
    wait("the 80-day-old message", || {
        has_post(&mika, &space, "From last quarter")
    });
    assert!(!has_post(&mika, &space, "From long ago"));
    assert!(!has_post(&mika, &space, "Too early"));
    // A shorter retention removes what is older at once.
    let links = ok(&ken, json!({"action": "weld_links", "space": space}));
    assert_eq!(links[0]["messages_in"], 3, "{links}");
    let up = ok(
        &ken,
        json!({"action": "weld_update", "link": link, "retention_days": 30}),
    );
    assert_eq!(up["keep_days"], 30);
    assert!(!has_post(&mika, &space, "From last quarter"));
    assert!(has_post(&mika, &space, "Launch plan is ready"));

    // A delete in Slack deletes here too.
    s.event(
        "Ev6",
        json!({"type": "message", "subtype": "message_deleted", "channel": CHANNEL,
            "deleted_ts": root, "ts": ts_ago(0, 6), "channel_type": "channel", "hidden": true}),
    );
    wait("the delete", || {
        !has_post(&mika, &space, "Launch plan is ready")
    });

    // Only signed requests from the pinned gateway reach the company.
    let body = json!({"link": link, "messages": [{"kind": "message", "ts": ts_ago(0, 7),
        "name": "Mallory", "text": "Forged"}]});
    let r = reqwest::blocking::Client::new()
        .post(format!("{ub}/v1/weld/company/messages"))
        .json(&body)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let stranger = DeviceKey::generate();
    let bytes = serde_json::to_vec(&body).unwrap();
    let target = format!("{ub}/v1/weld/company/messages");
    let kid = blastfurnace_proto::federation::key_id(&stranger.public());
    let h = httpsig::sign(
        &stranger,
        &kid,
        "POST",
        &target,
        "gw.test",
        &bytes,
        now_s(),
        "n-1",
    );
    let r = reqwest::blocking::Client::new()
        .post(&target)
        .header("content-type", "application/json")
        .header("signature-input", &h.signature_input)
        .header("signature", &h.signature)
        .header("content-digest", &h.content_digest)
        .header("blastfurnace-from", &h.from)
        .body(bytes)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    // Slack requests with the wrong secret are refused too.
    let (code, _) = s.post(
        "/v1/weld/slack/events",
        "{}",
        "application/json",
        "another-secret-of-some-length",
    );
    assert_eq!(code, 403);
    assert!(!has_post(&mika, &space, "Forged"));

    // Agents in the space get no cloud AI: the label is local_only.
    let st = ok(&ken, json!({"action": "weld_status"}));
    assert_eq!(st["active"], 1);
    assert_eq!(st["company_name"], "Beta Corp");

    // Ken ends the weld: a notice in Slack, the app leaves the channel.
    ok(&ken, json!({"action": "weld_disconnect", "link": link}));
    sent(&seen, "chat.postMessage", |f| {
        f["text"].contains("no longer welded")
    });
    sent(&seen, "conversations.leave", |f| f["channel"] == CHANNEL);
    let links = ok(&ken, json!({"action": "weld_links"}));
    assert_eq!(links[0]["state"], "disconnected");
    s.message("Ev7", "U1", "After the end", &ts_ago(0, 8), None);
    std::thread::sleep(Duration::from_millis(800));
    assert!(!has_post(&mika, &space, "After the end"));
    let g = ok(&op, json!({"action": "weld_gateway"}));
    assert_eq!(g["links"][0]["state"], "disconnected");
}

#[test]
fn a_company_welds_directly_with_its_own_slack_app() {
    let d = tempfile::tempdir().unwrap();
    let dc = tempfile::tempdir().unwrap();
    let node = start(d.path());
    let u = node.url.clone();
    let seen: Seen = Arc::default();
    let api = slack(seen.clone(), runtime_secret(), false);
    let ken = client(dc.path(), "ken");
    ok(
        &ken,
        json!({"action": "register", "server": u, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(&ken, json!({"action": "create_space", "name": "Partners"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    // No gateway, no federation: nothing to weld through.
    let e = err(&ken, json!({"action": "weld_invite", "space": space}));
    assert!(e.contains("gateway"), "{e}");
    // Ken runs the Slack app himself; Acme's admin made it from the
    // manifest and shared its bot token.
    ok(
        &ken,
        json!({"action": "weld_gateway", "enabled": true, "signing_secret": SIGNING, "api": api}),
    );
    let inst = ok(
        &ken,
        json!({"action": "weld_gateway", "bot_token": "xoxb-test-1"}),
    );
    assert_eq!(inst["plan"], "paid");
    let inv = ok(
        &ken,
        json!({"action": "weld_invite", "space": space, "gateway": "direct", "company_name": "Beta Corp", "retention_days": 400}),
    );
    let (link, code) = (
        inv["link"].as_str().unwrap().to_string(),
        inv["code"].as_str().unwrap().to_string(),
    );
    let s = Slack {
        url: u.clone(),
        http: reqwest::blocking::Client::new(),
    };
    // The bare code works as well as "connect <code>".
    assert!(s.command("UADMIN", &code).contains("Approved on this side"));
    let acc = ok(
        &ken,
        json!({"action": "weld_accept", "request": link, "ai": "not_allowed"}),
    );
    assert_eq!(acc["gateway"], "direct");
    assert_eq!(acc["keep_days"], 400);
    assert_eq!(acc["ai"], "not_allowed");
    sent(&seen, "chat.postMessage", |f| {
        f["text"].contains("now welded")
    });
    // A paid workspace: 100 days old is within the retention.
    let old = ts_ago(100, 1);
    s.message("Ev1", "U1", "Hello from Acme", &old, None);
    wait("the message", || has_post(&ken, &space, "Hello from Acme"));
    let post = welded_posts(&ken, &space)[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "Hi Mia"}),
    );
    let r = sent(&seen, "chat.postMessage", |f| f["text"].contains("Hi Mia"));
    assert!(r["text"].starts_with("*Ken* · Beta Corp · _via Blastfurnace_"));
    // An edit in Slack edits the post.
    s.event(
        "Ev2",
        json!({"type": "message", "subtype": "message_changed", "channel": CHANNEL, "hidden": true,
            "ts": ts_ago(0, 2), "channel_type": "channel",
            "message": {"type": "message", "user": "U1", "text": "Hello again from Acme", "ts": old},
            "previous_message": {"type": "message", "user": "U1", "text": "Hello from Acme", "ts": old}}),
    );
    wait("the edit", || {
        has_post(&ken, &space, "Hello again from Acme")
    });
    // Acme's admin ends it from Slack.
    assert!(s
        .command("U1", "disconnect")
        .contains("Only a workspace admin"));
    assert!(s
        .command("UADMIN", "disconnect")
        .contains("no longer welded"));
    let l = ok(&ken, json!({"action": "weld_links", "space": space}));
    assert_eq!(l[0]["state"], "disconnected");
    assert!(s.command("UADMIN", "status").contains("isn't welded"));
}
