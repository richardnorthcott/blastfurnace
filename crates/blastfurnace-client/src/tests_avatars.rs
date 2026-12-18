// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: profile pictures (feature `avatars`) for people, agents,
//! partners' people and Counter customers, Gravatar through a stand-in.

use super::tests::{client, err, ok, start_server};
use super::*;
use blastfurnace_proto::avatar::samples;
use serde_json::{json, Value};
use sha2::Digest;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

fn wait(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..120 {
        if f() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("timed out waiting for {what}");
}

fn token(c: &Client) -> String {
    c.require_session().unwrap().token
}

fn b64(b: &[u8]) -> String {
    blastfurnace_proto::b64(b)
}

fn sha(b: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(b))
}

fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
    let p = dir.path().join(name);
    std::fs::write(&p, bytes).unwrap();
    p.to_string_lossy().into_owned()
}

fn hash_of(v: &Value) -> String {
    v["avatar"]["hash"].as_str().unwrap_or_default().to_string()
}

#[test]
fn people_and_agents_set_their_pictures() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let http = reqwest::blocking::Client::new();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let scout = client(&dir, "scout");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    ok(
        &scout,
        json!({"action": "register", "server": url, "handle": "scout", "name": "Scout", "password": "an agent's long password", "agent": true}),
    );
    let ids: Vec<String> = [&aiko, &ken, &scout]
        .iter()
        .map(|c| c.require_session().unwrap().account)
        .collect();
    let (aiko_id, ken_id, scout_id) = (&ids[0], &ids[1], &ids[2]);

    // Aiko's picture leaves her device without its text chunk.
    let png = samples::png(64, 64, "taken at home, 35.6N 139.7E");
    let set = ok(
        &aiko,
        json!({"action": "avatar_set", "file": write(&dir, "me.png", &png)}),
    );
    let hash = hash_of(&set);
    assert_eq!(set["avatar"]["mime"], "image/png", "{set}");
    assert_eq!(set["avatar"]["width"], 64);
    assert_eq!(set["avatar"]["url"], format!("/v1/avatars/{hash}"));
    assert_ne!(hash, sha(&png), "the picture was sent as it was");

    // Served to anyone who knows the name, as an image that can't run.
    let r = http
        .get(format!("{url}/v1/avatars/{hash}?s=64"))
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    let h = r.headers().clone();
    assert_eq!(h["content-type"], "image/png");
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert_eq!(h["content-security-policy"], "default-src 'none'; sandbox");
    assert_eq!(h["cache-control"], "public, max-age=31536000, immutable");
    assert_eq!(h["etag"], format!("\"{hash}\""));
    assert!(h["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("inline"));
    let bytes = r.bytes().unwrap();
    assert_eq!(sha(&bytes), hash);
    assert!(!bytes.windows(10).any(|w| w == b"taken at h"));
    let r = http
        .get(format!("{url}/v1/avatars/{hash}"))
        .header("if-none-match", format!("\"{hash}\""))
        .send()
        .unwrap();
    assert_eq!(r.status(), 304);
    assert_eq!(
        http.get(format!("{url}/v1/avatars/{}", "0".repeat(64)))
            .send()
            .unwrap()
            .status(),
        404
    );
    // By account: only when signed in.
    assert_eq!(
        http.get(format!("{url}/v1/avatars/{aiko_id}"))
            .send()
            .unwrap()
            .status(),
        401
    );
    let r = http
        .get(format!("{url}/v1/avatars/{aiko_id}"))
        .bearer_auth(token(&ken))
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "private, max-age=60");
    let f = ok(
        &ken,
        json!({"action": "avatar_fetch", "account": "aiko", "size": 128}),
    );
    assert_eq!(f["hash"], hash);
    assert_eq!(f["verified"], true);
    assert_eq!(f["mime"], "image/png");
    let saved = dir.path().join("aiko.png");
    let f = ok(
        &ken,
        json!({"action": "avatar_fetch", "hash": hash, "save_to": saved.to_string_lossy()}),
    );
    assert_eq!(f["path"], saved.to_string_lossy().as_ref());
    assert_eq!(sha(&std::fs::read(&saved).unwrap()), hash);

    // It appears wherever Aiko does: people, members, the feed, the post.
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Studio", "kind": "open"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Hello", "body": "hi"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&ken, json!({"action": "join", "space": space}));
    ok(&ken, json!({"action": "sync"}));
    let shown = ok(&ken, json!({"action": "avatar", "account": "aiko"}));
    assert_eq!(hash_of(&shown), hash, "{shown}");
    let people = ok(&ken, json!({"action": "people"}));
    let p = people
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == *aiko_id)
        .unwrap();
    assert_eq!(hash_of(p), hash);
    // Without a picture there is no avatar field (old apps see nothing new).
    let k = people
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == *ken_id)
        .unwrap();
    assert!(k.get("avatar").is_none(), "{k}");
    let members = ok(&ken, json!({"action": "members", "space": space}));
    let m = members
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["person"]["id"] == *aiko_id)
        .unwrap();
    assert_eq!(hash_of(&m["person"]), hash);
    let feed = ok(&ken, json!({"action": "feed", "space": space}));
    assert_eq!(hash_of(&feed[0]["author"]), hash, "{}", feed[0]);
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    assert_eq!(hash_of(&tree["card"]["author"]), hash, "{tree}");
    // The views a web client reads say the same.
    let v: Value = http
        .get(format!("{url}/v1/view/feed?space={space}"))
        .bearer_auth(token(&ken))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(v.to_string().contains(&hash), "{v}");

    // What isn't a plain picture is refused, on the device and by the server.
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let e = err(&ken, json!({"action": "avatar_set", "data": b64(svg)}));
    assert!(e["error"].as_str().unwrap().contains("not SVG"), "{e}");
    let e = err(
        &ken,
        json!({"action": "avatar_set", "data": b64(&samples::png(1500, 20, ""))}),
    );
    assert!(e["error"].as_str().unwrap().starts_with("too large"), "{e}");
    let put = |body: Vec<u8>| -> (u16, Value) {
        let r = http
            .put(format!("{url}/v1/avatar"))
            .bearer_auth(token(&ken))
            .body(body)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap_or(Value::Null))
    };
    let (code, e) = put(svg.to_vec());
    assert_eq!(code, 400, "{e}");
    let (code, e) = put(b"just some words".to_vec());
    assert_eq!(code, 400, "{e}");
    let mut poly = samples::png(10, 10, "");
    poly.extend_from_slice(b"PK\x03\x04<html><script>x</script>");
    let (code, e) = put(poly);
    assert_eq!(code, 400, "{e}");
    assert!(e["error"].as_str().unwrap().contains("two things"), "{e}");
    let mut big = samples::png(10, 10, "");
    big.resize(2 * 1024 * 1024 + 10, 1);
    let (code, e) = put(big);
    assert_eq!(code, 400, "{e}");
    assert!(e["error"].as_str().unwrap().starts_with("too big"), "{e}");
    let (code, e) = put(samples::jpeg(2000, 300, ""));
    assert_eq!(code, 400, "{e}");

    // Ken's own, sent from an upload (f_ id), a JPEG with its EXIF.
    let up = ok(
        &ken,
        json!({"action": "file_upload", "local_file": write(&dir, "ken.jpg", &samples::jpeg(200, 100, "GPS 35.6N"))}),
    );
    let set = ok(
        &ken,
        json!({"action": "avatar_set", "file": up["file"]["id"]}),
    );
    assert_eq!(set["avatar"]["mime"], "image/jpeg", "{set}");
    let ken_hash = hash_of(&set);

    // An agent's picture: not by just anyone; by its app's manager or a
    // server admin; by the agent itself.
    let gif = samples::gif(32, 32);
    let e = err(
        &ken,
        json!({"action": "avatar_set", "account": "scout", "data": b64(&gif)}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    let set = ok(
        &aiko,
        json!({"action": "avatar_set", "account": "scout", "data": b64(&gif)}),
    );
    assert_eq!(set["account"], *scout_id);
    assert_eq!(set["avatar"]["mime"], "image/gif");
    let webp = samples::webp(48, 48, true);
    ok(&scout, json!({"action": "avatar_set", "data": b64(&webp)}));
    let app = ok(
        &ken,
        json!({"action": "app_create", "manifest": {"name": "Kiln", "delivery": {"mode": "poll"}}}),
    );
    let bot = app["app"]["account"].as_str().unwrap().to_string();
    ok(
        &ken,
        json!({"action": "avatar_set", "account": bot, "data": b64(&samples::png(20, 20, ""))}),
    );
    let e = err(
        &scout,
        json!({"action": "avatar_set", "account": bot, "data": b64(&samples::png(20, 20, ""))}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    // People's pictures are their own; a server admin may take one down.
    let e = err(
        &ken,
        json!({"action": "avatar_set", "account": "aiko", "data": b64(&gif)}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    let e = err(&ken, json!({"action": "avatar_clear", "account": "aiko"}));
    assert_eq!(e["code"], "forbidden", "{e}");
    let c = ok(&aiko, json!({"action": "avatar_clear", "account": "ken"}));
    assert_eq!(c["avatar"], Value::Null);
    // A picture nothing uses is no longer served.
    assert_eq!(
        http.get(format!("{url}/v1/avatars/{ken_hash}"))
            .send()
            .unwrap()
            .status(),
        404
    );
    // Clearing your own.
    ok(&aiko, json!({"action": "avatar_clear"}));
    ok(&ken, json!({"action": "sync"}));
    let shown = ok(&ken, json!({"action": "avatar", "account": "aiko"}));
    assert_eq!(shown["avatar"], Value::Null, "{shown}");

    // Changing pictures over and over is limited.
    let mut refused = None;
    for i in 0..40u32 {
        let r = http
            .put(format!("{url}/v1/avatar"))
            .bearer_auth(token(&scout))
            .body(samples::png(10 + i, 10, ""))
            .send()
            .unwrap();
        if r.status() != 200 {
            refused = Some((i, r.status().as_u16()));
            break;
        }
    }
    let (i, code) = refused.expect("never limited");
    assert_eq!(code, 429);
    assert!(i <= 30, "limited only after {i}");
}

/// Two servers sharing a space: Beta learns Aiko's picture with the
/// directory and fetches the bytes from Alpha.
#[test]
fn partners_fetch_pictures_from_the_home_server() {
    let (ua, _sa) = start_server();
    let (ub, _sb) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": ua, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": ub, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let aiko_id = aiko.require_session().unwrap().account;
    ok(
        &aiko,
        json!({"action": "federation_settings", "enabled": true, "domain": "alpha.test", "url": ua, "hosts": {"beta.test": ub}}),
    );
    ok(
        &ken,
        json!({"action": "federation_settings", "enabled": true, "domain": "beta.test", "url": ub, "hosts": {"alpha.test": ua}}),
    );
    let first = ok(
        &aiko,
        json!({"action": "avatar_set", "data": b64(&samples::png(40, 40, ""))}),
    );
    let first = hash_of(&first);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Joint", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Before", "body": "one"}),
    );
    let inv = ok(
        &aiko,
        json!({"action": "federation_invite", "space": space, "domain": "beta.test"}),
    );
    let link = inv["link"].as_str().unwrap().to_string();
    ok(
        &ken,
        json!({"action": "federation_accept", "request": link}),
    );
    let seen = |want: &str| {
        let _ = ken.sync(0);
        ken.with_store(|s| s.account(&aiko_id))
            .unwrap()
            .and_then(|a| a.avatar)
            .as_deref()
            == Some(want)
    };
    wait("Beta learns Aiko's picture", || seen(&first));
    // Ken's server fetches it from Alpha, checks it, and serves it.
    let f = ok(&ken, json!({"action": "avatar_fetch", "account": aiko_id}));
    assert_eq!(f["hash"], first);
    assert_eq!(f["verified"], true);
    let r = reqwest::blocking::get(format!("{ub}/v1/avatars/{first}")).unwrap();
    assert_eq!(r.status(), 200);
    // A change travels with Aiko's next event in the space.
    let second = hash_of(&ok(
        &aiko,
        json!({"action": "avatar_set", "data": b64(&samples::webp(30, 30, false))}),
    ));
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "After", "body": "two"}),
    );
    wait("Beta learns the new picture", || seen(&second));
    let f = ok(&ken, json!({"action": "avatar_fetch", "hash": second}));
    assert_eq!(f["mime"], "image/webp");
    // Ken can't set Aiko's picture on his own server.
    let e = err(
        &ken,
        json!({"action": "avatar_set", "account": aiko_id, "data": b64(&samples::png(8, 8, ""))}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
}

static NEXT_IP: AtomicU32 = AtomicU32::new(1);

fn fresh_ip() -> String {
    let n = NEXT_IP.fetch_add(1, Ordering::SeqCst);
    format!("203.0.{}.{}", 113 + n / 250 % 2, n % 250 + 1)
}

/// A stand-in for Gravatar: a picture for the addresses it knows, 404 for
/// the rest; records the paths it was asked for.
fn gravatar(known: &[&str]) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/avatar/", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let a2 = asked.clone();
    let pictures: Vec<(String, Vec<u8>)> = known
        .iter()
        .enumerate()
        .map(|(i, e)| {
            (
                sha(e.trim().to_lowercase().as_bytes()),
                samples::png(80 + i as u32, 80, "from gravatar"),
            )
        })
        .collect();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                    break;
                }
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            a2.lock().unwrap().push(path.clone());
            let key = path
                .trim_start_matches("/avatar/")
                .split('?')
                .next()
                .unwrap_or("");
            let found = pictures.iter().find(|(k, _)| k == key);
            let (code, body) = match found {
                Some((_, b)) if path.contains("d=404") => ("200 OK", b.clone()),
                _ => ("404 Not Found", b"no".to_vec()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {code}\r\ncontent-type: image/png\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    (base, asked)
}

#[test]
fn counter_customers_upload_or_use_gravatar() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let http = reqwest::blocking::Client::new();
    let (gbase, asked) = gravatar(&["ada@example.com", "carol@example.com"]);
    blastfurnace_server::avatars::set_gravatar_base(Some(&gbase));

    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko Mori", "password": "correct horse battery"}),
    );
    let aiko_id = aiko.require_session().unwrap().account;
    let staff = hash_of(&ok(
        &aiko,
        json!({"action": "avatar_set", "data": b64(&samples::png(50, 50, ""))}),
    ));
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Help Desk", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "pics", "name": "Pics", "pow_bits": 8}),
    );
    let api = format!("{url}/v1/public/desk/pics");
    let call = |method: &str,
                path: &str,
                body: Option<Value>,
                hs: &[(&str, &str)],
                ip: Option<&str>|
     -> (u16, Value) {
        let ip = ip.map(String::from).unwrap_or_else(fresh_ip);
        let mut rb = match method {
            "GET" => http.get(format!("{api}{path}")),
            _ => http.post(format!("{api}{path}")),
        }
        .header("x-forwarded-for", ip);
        for (k, v) in hs {
            rb = rb.header(*k, *v);
        }
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let r = rb.send().unwrap();
        (r.status().as_u16(), r.json().unwrap_or(Value::Null))
    };
    let stamp = || -> (String, String) {
        let (_, s) = call("GET", "/stamp", None, &[], None);
        let (st, bits) = (
            s["stamp"].as_str().unwrap().to_string(),
            s["bits"].as_u64().unwrap(),
        );
        for i in 0u64.. {
            let h = sha2::Sha256::digest(format!("{st}:{i}").as_bytes());
            let mut z = 0u64;
            for b in h.iter() {
                if *b == 0 {
                    z += 8;
                } else {
                    z += b.leading_zeros() as u64;
                    break;
                }
            }
            if z >= bits {
                return (st, i.to_string());
            }
        }
        unreachable!()
    };
    let write =
        |path: &str, mut body: Value, hs: &[(&str, &str)], ip: Option<&str>| -> (u16, Value) {
            let (s, n) = stamp();
            body["stamp"] = json!(s);
            body["nonce"] = json!(n);
            call("POST", path, Some(body), hs, ip)
        };
    let open = |email: &str| -> String {
        let (code, t) = write(
            "/tickets",
            json!({"kind": "question", "name": "Ada Lovelace", "email": email, "subject": "Pictures", "body": "How do pictures work?"}),
            &[],
            None,
        );
        assert_eq!(code, 200, "{t}");
        t["token"].as_str().unwrap().to_string()
    };

    // A customer has no picture until they choose one.
    let ada = open("ada@example.com");
    let tk = [("x-counter-token", ada.as_str())];
    let (code, p) = call("GET", "/picture", None, &tk, None);
    assert_eq!(code, 200, "{p}");
    assert_eq!(p["use"], "none");
    assert_eq!(p["avatar"], Value::Null);
    assert_eq!(p["gravatar_default"], false);
    // Without a token, nothing.
    let (code, _) = call("GET", "/picture", None, &[], None);
    assert_eq!(code, 401);

    // An upload: cleaned, and served from this server.
    let (code, p) = write(
        "/picture",
        json!({"use": "upload", "data": b64(&samples::jpeg(120, 120, "camera serial 99"))}),
        &tk,
        None,
    );
    assert_eq!(code, 200, "{p}");
    let up = hash_of(&p);
    let r = http.get(format!("{url}/v1/avatars/{up}")).send().unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/jpeg");
    // Refused: not a picture, and SVG.
    let (code, e) = write(
        "/picture",
        json!({"use": "upload", "data": b64(b"<svg onload=alert(1)>")}),
        &tk,
        None,
    );
    assert_eq!(code, 400, "{e}");
    let (code, e) = write(
        "/picture",
        json!({"use": "upload", "data": b64(&samples::png(3000, 3000, ""))}),
        &tk,
        None,
    );
    assert_eq!(code, 400, "{e}");

    // The team answers; the customer's page shows both pictures and
    // nothing else about either person.
    let tid = ok(&aiko, json!({"action": "counter", "space": space}))["tickets"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "ticket_reply", "ticket": tid, "body": "Pick one on your ticket's page."}),
    );
    let (code, t) = call("GET", "/ticket", None, &tk, None);
    assert_eq!(code, 200, "{t}");
    let msgs = t["messages"].as_array().unwrap();
    assert_eq!(hash_of(&msgs[0]), up, "{t}");
    assert_eq!(hash_of(&msgs[1]), staff, "{t}");
    let text = t.to_string();
    assert!(!text.contains(&aiko_id) && !text.contains("aiko"), "{t}");
    // Staff see the customer's picture on the ticket.
    let desk = ok(&aiko, json!({"action": "counter", "space": space}));
    assert_eq!(hash_of(&desk["tickets"][0]), up, "{desk}");
    let one = ok(&aiko, json!({"action": "ticket", "ticket": tid}));
    assert_eq!(hash_of(&one), up);
    // On The Forecourt too, once public.
    ok(
        &aiko,
        json!({"action": "ticket_update", "ticket": tid, "public": true}),
    );
    let n = t["number"].as_i64().unwrap().to_string();
    let (_, f) = call("GET", &format!("/forum?number={n}"), None, &[], None);
    let fm = &f["topics"][0]["messages"];
    assert_eq!(hash_of(&fm[0]), up, "{f}");
    assert_eq!(hash_of(&fm[1]), staff, "{f}");
    assert!(!f.to_string().contains("example.com"), "{f}");
    // The page may show pictures from this server only.
    let r = http.get(format!("{url}/desk/pics")).send().unwrap();
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.contains("img-src 'self'"), "{csp}");
    assert!(r.text().unwrap().contains("/picture"));

    // Gravatar: this server fetches it (by the address's hash) and serves it.
    let (code, p) = write("/picture", json!({"use": "gravatar"}), &tk, None);
    assert_eq!(code, 200, "{p}");
    assert_eq!(p["use"], "gravatar");
    let g = hash_of(&p);
    assert!(!g.is_empty() && g != up, "{p}");
    {
        let a = asked.lock().unwrap();
        assert_eq!(a.len(), 1, "{a:?}");
        assert!(
            a[0].contains(&sha(b"ada@example.com")) && a[0].contains("d=404"),
            "{a:?}"
        );
        assert!(!a[0].contains("ada"), "the address itself went to Gravatar");
    }
    let r = http.get(format!("{url}/v1/avatars/{g}")).send().unwrap();
    assert_eq!(r.status(), 200);
    assert!(!r
        .bytes()
        .unwrap()
        .windows(13)
        .any(|w| w == b"from gravatar"));
    // Choosing it again uses the cache.
    write("/picture", json!({"use": "none"}), &tk, None);
    let (_, p) = write("/picture", json!({"use": "gravatar"}), &tk, None);
    assert_eq!(hash_of(&p), g);
    assert_eq!(asked.lock().unwrap().len(), 1);
    // No Gravatar: none shown, and that answer is cached too.
    let bob = open("bob@example.com");
    let bk = [("x-counter-token", bob.as_str())];
    let (code, p) = write("/picture", json!({"use": "gravatar"}), &bk, None);
    assert_eq!(code, 200, "{p}");
    assert_eq!(p["avatar"], Value::Null);
    assert_eq!(asked.lock().unwrap().len(), 2);
    write("/picture", json!({"use": "gravatar"}), &bk, None);
    assert_eq!(asked.lock().unwrap().len(), 2, "the miss wasn't cached");

    // Nobody else's Gravatar is fetched while the default is off.
    let carol = open("carol@example.com");
    let ck = [("x-counter-token", carol.as_str())];
    let (_, t) = call("GET", "/ticket", None, &ck, None);
    assert_eq!(t["messages"][0]["avatar"], Value::Null);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(asked.lock().unwrap().len(), 2);
    // With it on, customers who haven't chosen show theirs (fetched in
    // the background).
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"counter_gravatar_default": true}}),
    );
    let (_, p) = call("GET", "/picture", None, &ck, None);
    assert_eq!(p["use"], "gravatar");
    assert_eq!(p["chosen"], false);
    let mut carol_hash = String::new();
    wait("Carol's Gravatar", || {
        let (_, t) = call("GET", "/ticket", None, &ck, None);
        carol_hash = hash_of(&t["messages"][0]);
        !carol_hash.is_empty()
    });
    assert_eq!(asked.lock().unwrap().len(), 3);
    // A customer who chose none stays without one.
    let (_, p) = write("/picture", json!({"use": "none"}), &ck, None);
    assert_eq!(p["avatar"], Value::Null);

    // Picture changes are limited per network address.
    let dan = open("dan@example.com");
    let tk = [("x-counter-token", dan.as_str())];
    let ip = fresh_ip();
    let mut codes = vec![];
    for _ in 0..11 {
        codes.push(write("/picture", json!({"use": "none"}), &tk, Some(&ip)).0);
    }
    assert_eq!(codes[..10], [200; 10], "{codes:?}");
    assert_eq!(codes[10], 429, "{codes:?}");

    blastfurnace_server::avatars::set_gravatar_base(None);
}
