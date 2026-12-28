// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Accounts limited to areas (feature `access.areas`), end to end: what a
//! limited member still reaches, everything else staying closed on every
//! way in, what happens the moment the limit is set, and lifting it.

use crate::tests::{client, err, http, ok, start_server, start_server_on};
use crate::Client;
use serde_json::{json, Value};
use std::io::Read;
use std::time::{Duration, Instant};

const PW: &str = "correct horse battery";
const ALL: [&str; 3] = ["calendar", "support", "community"];

fn register(c: &Client, url: &str, handle: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW}),
    );
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn space(c: &Client, name: &str, kind: &str) -> String {
    text(
        &ok(
            c,
            json!({"action": "create_space", "name": name, "kind": kind}),
        )["space"],
    )
}

fn add(c: &Client, space: &str, handle: &str) {
    ok(
        c,
        json!({"action": "add_member", "space": space, "handle": handle}),
    );
}

fn post(c: &Client, space: &str, title: &str) -> String {
    text(
        &ok(
            c,
            json!({"action": "post", "space": space, "title": title, "body": "words"}),
        )["post"],
    )
}

fn me(c: &Client) -> String {
    c.session().unwrap().unwrap().account
}

fn token(c: &Client) -> String {
    c.session().unwrap().unwrap().token.to_string()
}

fn sync(c: &Client) -> Value {
    ok(c, json!({"action": "sync"}))
}

fn names(c: &Client) -> Vec<String> {
    let mut v: Vec<String> = ok(c, json!({"action": "spaces"}))
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] != "dm")
        .map(|s| text(&s["name"]))
        .collect();
    v.sort();
    v
}

fn count(c: &Client, sql: &str, space: &str) -> i64 {
    c.with_store(|s| Ok(s.conn().query_row(sql, [space], |r| r.get(0))?))
        .unwrap()
}

fn call(url: &str, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
    let mut r = http()
        .request(method.parse().unwrap(), format!("{url}{path}"))
        .bearer_auth(token);
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r.send().unwrap();
    (r.status().as_u16(), r.json().unwrap_or(Value::Null))
}

fn outside(v: &Value) {
    assert!(v.to_string().contains("outside_areas"), "{v}");
}

struct Team {
    /// Runs the server.
    aiko: Client,
    /// Support staff.
    ken: Client,
    /// A developer.
    mio: Client,
    /// Closed, with a custom role, so that every device checks who may
    /// remove whom.
    dev: String,
    open: String,
    help: String,
    village: String,
    dm: String,
}

fn team(url: &str, dir: &tempfile::TempDir) -> Team {
    let (aiko, ken, mio) = (client(dir, "aiko"), client(dir, "ken"), client(dir, "mio"));
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken"), (&mio, "mio")] {
        register(c, url, h);
    }
    let dev = space(&aiko, "Dev", "closed");
    let open = space(&aiko, "Hallway", "open");
    let help = space(&aiko, "Help", "closed");
    let village = space(&aiko, "Village", "open");
    ok(
        &aiko,
        json!({"action": "add_member", "space": help, "handle": "furnace", "role": "agent"}),
    );
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": help, "slug": "help", "name": "Help", "open": true, "forecourt": true}),
    );
    ok(
        &aiko,
        json!({"action": "community_enable", "space": village}),
    );
    ok(
        &aiko,
        json!({"action": "role_set", "space": dev, "role": "lead", "name": "Lead", "position": 500}),
    );
    for s in [&dev, &open, &help, &village] {
        add(&aiko, s, "ken");
        add(&aiko, s, "mio");
        post(&aiko, s, "Before");
    }
    let dm = text(&ok(&aiko, json!({"action": "dm", "handles": ["ken"]}))["space"]);
    for c in [&aiko, &ken, &mio] {
        sync(c);
    }
    Team {
        aiko,
        ken,
        mio,
        dev,
        open,
        help,
        village,
        dm,
    }
}

fn limit(admin: &Client, who: &Client, areas: &[&str], leave: bool) -> Value {
    ok(
        admin,
        json!({"action": "access_set", "account": me(who), "areas": areas, "leave": leave}),
    )
}

#[test]
fn support_staff_keep_their_areas_and_lose_the_rest() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let (aiko, ken, mio) = (&t.aiko, &t.ken, &t.mio);

    // The choices come from the server.
    let v = ok(aiko, json!({"action": "access"}));
    assert_eq!(v["presets"][0]["name"], "Support staff");
    assert_eq!(v["presets"][0]["areas"], json!(ALL));
    err(ken, json!({"action": "access"}));
    err(ken, json!({"action": "access_members"}));
    err(
        ken,
        json!({"action": "access_set", "account": me(mio), "areas": ALL}),
    );

    // Still in other spaces: they are listed and nothing changes.
    let v = limit(aiko, ken, &ALL, false);
    assert_eq!(v["code"], "in_other_spaces", "{v}");
    assert_eq!(v["can_leave"], true);
    let listed: Vec<&str> = v["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(listed, ["Dev", "Hallway"]);
    sync(ken);
    assert_eq!(names(ken), ["Dev", "Hallway", "Help", "Village"]);
    assert_eq!(ok(ken, json!({"action": "status"}))["areas"], Value::Null);

    let kept = token(ken);
    let pat = text(
        &ok(
            ken,
            json!({"action": "integration_token_create", "name": "Script", "spaces": [t.help], "scopes": ["post", "read"]}),
        )["token"],
    );
    let to = format!("/v1/spaces/{}/posts", t.help);
    let words = json!({"title": "From a script", "body": "x"});
    assert_eq!(call(&url, "POST", &to, &pat, Some(words.clone())).0, 200);

    // Ken's app waits for news when the limit is set.
    std::thread::scope(|s| {
        let waiting = s.spawn(|| {
            let at = Instant::now();
            let mut seen = ok(ken, json!({"action": "sync", "wait": 40}));
            while seen["access_changed"] != true && at.elapsed().as_secs() < 30 {
                seen = ok(ken, json!({"action": "sync", "wait": 40}));
            }
            (seen, at.elapsed())
        });
        std::thread::sleep(Duration::from_millis(1500));
        let v = limit(aiko, ken, &ALL, true);
        assert_eq!(v["left"], 2, "{v}");
        let (seen, took) = waiting.join().unwrap();
        assert_eq!(seen["access_changed"], true, "{seen}");
        assert!(took < Duration::from_secs(20), "{took:?}");
    });

    // His device deleted what it had of the two spaces.
    sync(ken);
    assert_eq!(names(ken), ["Help", "Village"]);
    assert_eq!(ok(ken, json!({"action": "status"}))["areas"], json!(ALL));
    for s in [&t.dev, &t.open] {
        for q in [
            "SELECT count(*) FROM posts WHERE space = ?1",
            "SELECT count(*) FROM events WHERE space = ?1",
            "SELECT count(*) FROM kept WHERE space = ?1",
        ] {
            assert_eq!(count(ken, q, s), 0, "{q}");
        }
    }
    // Everyone else's device follows, with roles in the space too.
    for c in [aiko, mio] {
        sync(c);
        let q = format!(
            "SELECT count(*) FROM members WHERE space = ?1 AND account = '{}'",
            me(ken)
        );
        for (s, n) in [(&t.dev, 0), (&t.open, 0), (&t.help, 1), (&t.village, 1)] {
            assert_eq!(count(c, &q, s), n);
        }
    }

    // What support staff do goes on.
    let p = post(ken, &t.help, "Customer asks");
    ok(
        ken,
        json!({"action": "comment", "post": p, "body": "Looking"}),
    );
    post(ken, &t.village, "Welcome");
    ok(ken, json!({"action": "counters"}));
    ok(ken, json!({"action": "counter", "space": t.help}));
    ok(ken, json!({"action": "community", "space": t.village}));
    ok(
        ken,
        json!({"action": "calendar_add", "title": "Shift", "start": "2026-12-29T09:00"}),
    );
    ok(ken, json!({"action": "calendar"}));
    let dm = ok(ken, json!({"action": "dm", "handles": ["mio"]}));
    post(ken, &text(&dm["space"]), "Can you look?");
    post(ken, &t.dm, "Hello");
    ok(ken, json!({"action": "find", "query": "customer"}));
    sync(ken);
    assert_eq!(sync(ken)["failed"], 0);

    // The rest of the server is closed.
    outside(&err(ken, json!({"action": "library"})));
    outside(&err(ken, json!({"action": "joinable"})));
    for s in [&t.dev, &t.open] {
        let to = format!("/v1/spaces/{s}/events?since=0");
        assert_eq!(call(&url, "GET", &to, &kept, None).0, 404);
    }
    // Nobody can bring him back in, an admin neither.
    for s in [&t.dev, &t.open] {
        let v = ok_or_err(
            aiko,
            json!({"action": "add_member", "space": s, "handle": "ken"}),
        );
        outside(&v);
    }
    // Tokens that act for him stop.
    assert_eq!(call(&url, "POST", &to, &pat, Some(words.clone())).0, 401);

    // Full access again: he can be added again, and the token works.
    ok(
        aiko,
        json!({"action": "access_set", "account": me(ken), "areas": null}),
    );
    // Also when a sync nobody shows brought it.
    ken.sync_quiet(0).unwrap();
    assert_eq!(sync(ken)["access_changed"], true);
    assert_eq!(ok(ken, json!({"action": "status"}))["areas"], Value::Null);
    assert_eq!(names(ken), ["Help", "Village"]);
    ok(ken, json!({"action": "library"}));
    add(aiko, &t.dev, "ken");
    sync(ken);
    assert_eq!(names(ken), ["Dev", "Help", "Village"]);
    assert_eq!(call(&url, "POST", &to, &pat, Some(words)).0, 200);
}

/// The answer, whether or not the action worked.
fn ok_or_err(c: &Client, req: Value) -> Value {
    serde_json::from_str(&c.call_json(&req.to_string())).unwrap()
}

/// Every request the server has, asked by a limited account: those its
/// areas don't open are refused before they are looked at.
#[test]
fn every_other_request_is_refused() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    for areas in [&ALL[..], &["calendar"]] {
        limit(&t.aiko, &t.ken, areas, true);
        let areas: Vec<String> = areas.iter().map(|a| a.to_string()).collect();
        let tok = token(&t.ken);
        let doc: Value =
            serde_json::from_str(include_str!("../../../docs/reference/openapi.json")).unwrap();
        let mut refused = 0;
        for (path, ops) in doc["paths"].as_object().unwrap() {
            // Other hosts' addresses the document mentions.
            if path.starts_with("/api/v1/") {
                continue;
            }
            for m in ops.as_object().unwrap().keys() {
                let m = m.to_uppercase();
                if !["GET", "PUT", "POST", "DELETE", "PATCH"].contains(&m.as_str())
                    || blastfurnace_server::areas::route_open(&m, path, &areas)
                {
                    continue;
                }
                let mut at = String::new();
                for part in path.split('/').skip(1) {
                    at.push('/');
                    at.push_str(if part.starts_with('{') { "x" } else { part });
                }
                let (st, v) = call(&url, &m, &at, &tok, None);
                assert_eq!(
                    (st, &v["code"]),
                    (403, &json!("outside_areas")),
                    "{m} {path}: {v}"
                );
                refused += 1;
            }
        }
        assert!(refused > 300, "{refused}");
    }
}

/// Events are checked by kind and space, whatever app sends them.
#[test]
fn a_limited_account_sends_only_what_its_areas_need() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    limit(&t.aiko, &t.ken, &ALL, true);
    sync(&t.ken);
    let refused = |v: Value| {
        // Refused at once, or the event waits marked with why.
        let s = sync(&t.ken);
        assert!(
            v.to_string().contains("outside_areas")
                || s["failed"].as_i64().unwrap_or(0) > 0
                || s.to_string().contains("outside_areas"),
            "{v} {s}"
        );
    };
    refused(ok_or_err(
        &t.ken,
        json!({"action": "create_space", "name": "Mine", "kind": "secret"}),
    ));
    refused(ok_or_err(
        &t.ken,
        json!({"action": "task", "space": t.help, "title": "Build it"}),
    ));
    refused(ok_or_err(
        &t.ken,
        json!({"action": "join", "space": t.open}),
    ));
    let n = |sql: &str| count(&t.aiko, sql, &t.help);
    sync(&t.aiko);
    assert_eq!(n("SELECT count(*) FROM tasks WHERE space = ?1"), 0);
    assert_eq!(count(&t.aiko, "SELECT count(*) FROM members m JOIN accounts a ON a.id = m.account WHERE a.handle = 'ken' AND m.space = ?1", &t.open), 0);
}

/// A live stream and a request under way end with the limit.
#[test]
fn a_limit_ends_open_streams() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let room = ok(
        &t.aiko,
        json!({"action": "voice_room_create", "space": t.dev, "name": "Lounge"}),
    );
    let room = text(&room["id"]);
    let j = ok(&t.ken, json!({"action": "voice_join", "room": room}));
    let session = text(&j["session"]);
    let tok = token(&t.ken);
    let poll = format!("/v1/voice/rooms/{room}/signal?session={session}&after=100000&wait=25");
    let events = format!("/v1/voice/rooms/{room}/events?session={session}");
    std::thread::scope(|s| {
        let stream = s.spawn(|| {
            let mut r = http()
                .get(format!("{url}{events}"))
                .bearer_auth(&tok)
                .send()
                .unwrap();
            assert_eq!(r.status(), 200);
            let mut all = String::new();
            r.read_to_string(&mut all).unwrap();
            all
        });
        let polling = s.spawn(|| {
            let at = Instant::now();
            (call(&url, "GET", &poll, &tok, None), at.elapsed())
        });
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!stream.is_finished() && !polling.is_finished());
        limit(&t.aiko, &t.ken, &ALL, true);
        let ((st, v), took) = polling.join().unwrap();
        assert_eq!(st, 403, "{v}");
        outside(&v);
        assert!(took < Duration::from_secs(15), "{took:?}");
        assert!(stream.join().unwrap().contains("event: gone"));
    });
    // He is out of the room for the others too.
    let r = ok(&t.aiko, json!({"action": "voice_room", "room": room}));
    assert!(!r["live"].to_string().contains(&me(&t.ken)), "{r}");
}

#[test]
fn admin_keys_take_access_away_and_people_give_it_back() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let (st, k) = call(
        &url,
        "POST",
        "/v1/admin/keys",
        &token(&t.aiko),
        Some(json!({"name": "Pyrometer"})),
    );
    assert_eq!(st, 200, "{k}");
    let key = text(&k["key"]);
    let id = me(&t.ken);
    let to = format!("/v1/admin/members/{id}/access");
    let put = |b: Value| call(&url, "PUT", &to, &key, Some(b));

    let (st, v) = put(json!({"areas": ["support", "calendar"]}));
    assert_eq!((st, &v["code"]), (409, &json!("in_other_spaces")), "{v}");
    let (st, v) = put(json!({"areas": ["support", "calendar"], "leave": true}));
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["areas"], json!(["calendar", "support"]));
    // The community went too: it isn't one of the areas.
    assert_eq!(v["left"], 3);
    for b in [json!({"areas": null}), json!({"areas": ALL})] {
        let (st, v) = put(b);
        assert_eq!((st, &v["code"]), (403, &json!("needs_person")), "{v}");
    }
    let link = {
        limit(&t.aiko, &t.ken, &["calendar"], true);
        sync(&t.ken);
        text(&ok(&t.ken, json!({"action": "calendar_link"}))["url"])
    };
    let feed = link.split("/v1/").nth(1).unwrap().to_string();
    assert_eq!(
        http()
            .get(format!("{url}/v1/{feed}"))
            .send()
            .unwrap()
            .status(),
        200
    );
    // Another area instead is more access in part: a person's decision.
    assert_eq!(put(json!({"areas": ["support"]})).0, 403);
    limit(&t.aiko, &t.ken, &["support"], true);
    assert_ne!(
        http()
            .get(format!("{url}/v1/{feed}"))
            .send()
            .unwrap()
            .status(),
        200
    );
    outside(&err(&t.ken, json!({"action": "calendar"})));

    // Mistakes change nothing.
    for (b, want) in [
        (json!({}), 400),
        (json!({"areas": []}), 400),
        (json!({"areas": ["everything"]}), 400),
    ] {
        assert_eq!(put(b.clone()).0, want, "{b}");
    }
    let admin = format!("/v1/admin/members/{}/access", me(&t.aiko));
    let (st, v) = call(&url, "PUT", &admin, &key, Some(json!({"areas": ALL})));
    assert_eq!(st, 400, "{v}");
    let (st, _) = call(
        &url,
        "PUT",
        "/v1/admin/members/a_x/access",
        &key,
        Some(json!({"areas": ALL})),
    );
    assert_eq!(st, 404);

    // The list, whole, searched and in pages.
    let (_, v) = call(&url, "GET", "/v1/admin/members", &key, None);
    assert_eq!(v["total"], 3, "{v}");
    assert_eq!(v["members"][1]["areas"], json!(["support"]));
    assert_eq!(v["members"][1]["limited_by"], "aiko");
    assert_eq!(v["members"][0]["areas"], Value::Null);
    let (_, v) = call(&url, "GET", "/v1/admin/members?q=@KE", &key, None);
    assert_eq!(v["members"][0]["handle"], "ken");
    assert_eq!(v["total"], 1);
    let (_, v) = call(&url, "GET", "/v1/admin/members?limit=2", &key, None);
    assert_eq!(v["next"], "ken");
    let (_, v) = call(
        &url,
        "GET",
        "/v1/admin/members?limit=2&after=ken",
        &key,
        None,
    );
    assert_eq!(
        (&v["members"][0]["handle"], &v["next"]),
        (&json!("mio"), &Value::Null)
    );
}

/// The only owner of a space has to hand it over first.
#[test]
fn nobody_is_left_half_limited() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let own = space(&t.ken, "Ken's plans", "secret");
    let v = limit(&t.aiko, &t.ken, &ALL, true);
    assert_eq!(
        (&v["code"], &v["can_leave"]),
        (&json!("in_other_spaces"), &json!(false))
    );
    let of = |id: &str| {
        let l = v["spaces"].as_array().unwrap();
        l.iter().find(|s| s["id"] == id).unwrap().clone()
    };
    // Aiko isn't in it, so its name isn't told.
    assert_eq!(of(&own)["name"], Value::Null);
    assert_eq!(of(&own)["blocked"], "only_owner");
    assert_eq!(of(&t.dev)["blocked"], Value::Null);
    sync(&t.ken);
    assert_eq!(names(&t.ken).len(), 5);
    assert_eq!(
        ok(&t.ken, json!({"action": "status"}))["areas"],
        Value::Null
    );
}

#[test]
fn an_invite_makes_a_limited_account_that_stays_so() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let link = |c: &Client, spaces: &[&String], areas: Value| {
        ok_or_err(
            c,
            json!({"action": "invite_link", "spaces": spaces, "areas": areas, "add_furnace": true}),
        )
    };
    let v = link(&t.aiko, &[&t.dev], json!(ALL));
    assert!(v.to_string().contains("isn't in the areas"), "{v}");
    let v = link(&t.ken, &[], json!(ALL));
    assert_eq!(v["ok"], false, "{v}");

    let v = link(&t.aiko, &[&t.help], json!(["support"]));
    assert_eq!(v["result"]["areas"], json!(["support"]), "{v}");
    let code = text(&v["result"]["link"]);
    let code = code.rsplit('/').next().unwrap();
    let emi = client(&dir, "emi");
    ok(
        &emi,
        json!({"action": "register", "server": url, "handle": "emi", "name": "Emi", "password": PW, "invite": code}),
    );
    sync(&emi);
    assert_eq!(names(&emi), ["Help"]);
    assert_eq!(
        ok(&emi, json!({"action": "status"}))["areas"],
        json!(["support"])
    );
    outside(&err(&emi, json!({"action": "calendar"})));

    // The one-time code too.
    let v = ok(&t.aiko, json!({"action": "invite", "areas": ["calendar"]}));
    let yui = client(&dir, "yui");
    ok(
        &yui,
        json!({"action": "register", "server": url, "handle": "yui", "name": "Yui", "password": PW, "invite": v["code"]}),
    );
    sync(&yui);
    ok(&yui, json!({"action": "calendar"}));
    outside(&err(&yui, json!({"action": "joinable"})));

    // The limit is in the database, so a restart keeps it.
    let (emi_token, yui_token) = (token(&emi), token(&yui));
    let copy = tempfile::tempdir().unwrap();
    for f in std::fs::read_dir(sd.path()).unwrap() {
        let f = f.unwrap();
        if f.path().is_file() {
            std::fs::copy(f.path(), copy.path().join(f.file_name())).unwrap();
        }
    }
    let (again, _d) = start_server_on(copy);
    for tok in [emi_token, yui_token] {
        let (st, v) = call(&again, "GET", "/v1/library", &tok, None);
        assert_eq!((st, &v["code"]), (403, &json!("outside_areas")), "{v}");
    }
}
