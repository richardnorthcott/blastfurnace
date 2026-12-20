// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The Microsoft Teams bridge, end to end, against the server's own
//! stand-in for Microsoft (`teams::standin`).

use crate::tests::{client, ok, start_server};
use crate::Client;
use blastfurnace_server::teams::standin::{self, person_id, CLIENT, SECRET, TEAM, TENANT};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// The error a refused action answers.
fn err(c: &Client, req: Value) -> String {
    crate::tests::err(c, req).to_string()
}

struct World {
    ms: String,
    aiko: Client,
    ken: Client,
    space: String,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

impl World {
    /// A server, Aiko (its admin), Ken (a member of her space), and a
    /// stand-in for Microsoft that Teams isn't connected to yet.
    fn new() -> World {
        let (url, sd) = start_server();
        let dir = tempfile::tempdir().unwrap();
        let (aiko, ken) = (client(&dir, "aiko"), client(&dir, "ken"));
        for (c, h, n) in [(&aiko, "aiko", "Aiko"), (&ken, "ken", "Ken")] {
            ok(
                c,
                json!({"action": "register", "server": url, "handle": h, "name": n, "password": "correct horse battery"}),
            );
        }
        let s = ok(&aiko, json!({"action": "create_space", "name": "Studio"}));
        let space = s["space"].as_str().unwrap().to_string();
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": "ken"}),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(format!("http://{}", l.local_addr().unwrap()))
                    .unwrap();
                standin::serve(l, &url).await.unwrap();
            });
        });
        World {
            ms: rx.recv().unwrap(),
            aiko,
            ken,
            space,
            _dirs: (sd, dir),
        }
    }

    fn connect(&self) -> Value {
        ok(
            &self.aiko,
            json!({"action": "teams_connect", "tenant": TENANT, "client_id": CLIENT,
                "client_secret": SECRET, "base": self.ms}),
        )
    }

    /// Connected, the app in the team, and General linked to the space.
    fn linked() -> (World, String) {
        let w = World::new();
        w.connect();
        w.install("add");
        let l = ok(
            &w.aiko,
            json!({"action": "teams_link", "space": w.space, "team": TEAM, "channel": TEAM}),
        );
        let id = l["id"].as_str().unwrap().to_string();
        (w, id)
    }

    fn install(&self, action: &str) {
        let r = self.deliver(
            json!({"activity": {"type": "installationUpdate", "action": action, "text": null}}),
        );
        assert_eq!(r["status"], 200, "{r}");
        self.until("the team is seen", || {
            let n = &ok(&self.aiko, json!({"action": "teams_status"}))["connections"][0]["teams"];
            (*n == i64::from(action == "add")).then_some(())
        });
    }

    fn post(&self, what: &str, b: Value) -> Value {
        reqwest::blocking::Client::new()
            .post(format!("{}/standin/{what}", self.ms))
            .timeout(Duration::from_secs(30))
            .json(&b)
            .send()
            .unwrap()
            .json()
            .unwrap()
    }

    fn deliver(&self, b: Value) -> Value {
        self.post("deliver", b)
    }

    /// Writes in Teams; answers the message's id.
    fn say(&self, b: Value) -> String {
        let r = self.deliver(b);
        assert_eq!(r["status"], 200, "{r}");
        r["activity"]["id"].as_str().unwrap().to_string()
    }

    fn until<T>(&self, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(
                start.elapsed() < Duration::from_secs(40),
                "still waiting: {what}"
            );
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    /// Waits for what the bridge did in Teams (`sent`, `updated`, `deleted`).
    fn did(&self, list: &str, n: usize) -> Vec<Value> {
        self.until(list, || {
            let v: Value = reqwest::blocking::get(format!("{}/standin", self.ms))
                .unwrap()
                .json()
                .unwrap();
            let l = v[list].as_array().unwrap().clone();
            assert!(l.len() <= n, "too many {list}: {v}");
            (l.len() == n).then_some(l)
        })
    }

    fn posts(&self) -> Vec<Value> {
        ok(&self.ken, json!({"action": "sync"}));
        ok(&self.ken, json!({"action": "feed", "space": self.space}))
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["card"]["kind"] == "teams_message")
            .cloned()
            .collect()
    }

    fn post_titled(&self, title: &str) -> Value {
        self.until(title, || {
            self.posts().into_iter().find(|p| p["title"] == title)
        })
    }

    fn tree(&self, post: &Value) -> Value {
        ok(&self.ken, json!({"action": "sync"}));
        ok(&self.ken, json!({"action": "tree", "post": post["id"]}))
    }

    /// Waits until everything delivered so far is filed.
    fn settle(&self) {
        let t = format!("Settled {}", self.posts().len());
        self.say(json!({ "say": t }));
        self.post_titled(&t);
    }
}

#[test]
fn teams_is_set_up_by_admins() {
    let w = World::new();
    let good = json!({"action": "teams_connect", "tenant": TENANT, "client_id": CLIENT,
        "client_secret": SECRET, "base": w.ms});
    let with = |k: &str, v: &str| {
        let mut x = good.clone();
        x[k] = json!(v);
        x
    };
    assert!(err(&w.ken, good.clone()).contains("server admins"));
    let e = err(&w.aiko, with("client_secret", "another-secret"));
    assert!(
        e.contains("client_secret") && !e.contains("another-secret"),
        "{e}"
    );
    assert!(err(&w.aiko, with("client_id", "nope")).contains("client_id"));
    assert!(err(&w.aiko, with("tenant", "https://x")).contains("tenant"));
    assert!(err(&w.aiko, with("base", "http://192.0.2.1:80")).contains("only for tests"));
    assert_eq!(
        ok(&w.ken, json!({"action": "teams_status"}))["connected"],
        false
    );
    err(&w.ken, json!({"action": "teams_link_me"}));

    // A domain of the organisation finds its id, and names the connection.
    let c = ok(&w.aiko, with("tenant", "studio.example.com"));
    assert_eq!(c["tenant"], TENANT);
    assert_eq!(c["tenant_name"], "studio.example.com");
    assert!(c["events_url"]
        .as_str()
        .unwrap()
        .ends_with("/v1/teams/events"));
    assert!(c["consent_url"].is_null());
    let m = &c["manifest"];
    assert_eq!(m["bots"][0]["botId"], CLIENT);
    assert_eq!(m["webApplicationInfo"]["id"], CLIENT);
    assert_eq!(
        m["authorization"]["permissions"]["resourceSpecific"],
        json!([{"name": "ChannelMessage.Read.Group", "type": "Application"}])
    );
    // Connecting again is the same connection.
    assert_eq!(w.connect()["id"], c["id"]);
    let again = ok(&w.aiko, json!({"action": "teams_manifest"}));
    assert_eq!(&again["manifest"], m);
    err(&w.ken, json!({"action": "teams_manifest"}));
    let st = ok(&w.ken, json!({"action": "teams_status"}));
    assert_eq!(st["connections"][0]["status"], "connected");
    assert!(st["connections"][0]["events_url"].is_null());
    for c in [&w.aiko, &w.ken] {
        let t = ok(c, json!({"action": "teams_status"})).to_string();
        assert!(!t.contains(SECRET), "{t}");
    }

    // Nothing to pick until the app is in a team.
    assert_eq!(ok(&w.aiko, json!({"action": "teams_channels"})), json!([]));
    let link = json!({"action": "teams_link", "space": w.space, "team": TEAM, "channel": TEAM});
    assert!(err(&w.aiko, link.clone()).contains("isn't in that team"));
    w.install("add");
    assert!(err(&w.ken, json!({"action": "teams_channels"})).contains("space admins"));
    let ch = ok(&w.aiko, json!({"action": "teams_channels"}));
    let short: Vec<(&str, &str, bool)> = ch
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["channel_name"].as_str().unwrap(),
                c["kind"].as_str().unwrap(),
                c["available"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        short,
        [
            ("General", "standard", true),
            ("Design", "standard", true),
            ("Board", "private", false),
            ("Partners", "shared", false)
        ]
    );
    assert_eq!(ch[0]["team_name"], "Studio");
    let one = ok(
        &w.aiko,
        json!({"action": "teams_channels", "query": "desi"}),
    );
    assert_eq!(one.as_array().unwrap().len(), 1);

    assert!(err(&w.ken, link.clone()).contains("admin"));
    let mut board = link.clone();
    board["channel"] = json!("19:board@thread.tacv2");
    assert!(err(&w.aiko, board).contains("private"));
    let l = ok(&w.aiko, link.clone());
    assert_eq!(l["channel_name"], "General");
    assert_eq!(l["team_name"], "Studio");
    assert_eq!(l["outbound"], true);
    assert_eq!(ok(&w.aiko, link)["id"], l["id"]);
    let ls = ok(&w.ken, json!({"action": "teams_links", "space": w.space}));
    assert_eq!(ls[0]["channel"], TEAM);

    // A channel goes to one space; unlinking and disconnecting keep posts.
    let other = ok(&w.aiko, json!({"action": "create_space", "name": "Other"}));
    let twice =
        json!({"action": "teams_link", "space": other["space"], "team": TEAM, "channel": TEAM});
    assert!(err(&w.aiko, twice).contains("already linked"));
    err(&w.ken, json!({"action": "teams_unlink", "link": l["id"]}));
    err(&w.ken, json!({"action": "teams_disconnect"}));
    w.say(json!({"say": "Stays"}));
    w.post_titled("Stays");
    ok(&w.aiko, json!({"action": "teams_unlink", "link": l["id"]}));
    assert_eq!(ok(&w.aiko, json!({"action": "teams_links"})), json!([]));
    ok(&w.aiko, json!({"action": "teams_disconnect"}));
    assert_eq!(
        ok(&w.aiko, json!({"action": "teams_status"}))["connected"],
        false
    );
    assert_eq!(w.deliver(json!({"say": "Late"}))["status"], 401);
    assert_eq!(w.posts().len(), 1);
}

#[test]
fn teams_deliveries_are_checked() {
    let (w, _) = World::linked();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let other = "dddddddd-0000-4000-8000-000000000004";
    for (code, b) in [
        (401, json!({"key": "stranger"})),
        (401, json!({"claims": {"aud": other}})),
        (401, json!({"claims": {"iss": "https://sts.windows.net/"}})),
        (401, json!({"claims": {"exp": now - 3_600}})),
        (
            401,
            json!({"claims": {"serviceurl": "https://smba.trafficmanager.net/emea/"}}),
        ),
        (401, json!({"claims": {"serviceurl": null}})),
        // Signed, but pointing our token elsewhere.
        (
            403,
            json!({"activity": {"serviceUrl": "https://evil.example.com/"}}),
        ),
        (403, json!({"activity": {"channelId": "webchat"}})),
        (
            403,
            json!({"activity": {"conversation": {"tenantId": other}, "channelData": {"tenant": {"id": other}}}}),
        ),
        (
            403,
            json!({"activity": {"conversation": {"tenantId": other}}}),
        ),
        (413, json!({"say": "x".repeat(1_100_000)})),
    ] {
        let mut b = b;
        if b["say"].is_null() {
            b["say"] = json!("Forged");
        }
        let r = w.deliver(b.clone());
        assert_eq!(r["status"], code, "{} {}", r["body"], b["claims"]);
    }
    let http = reqwest::blocking::Client::new();
    let url = ok(&w.aiko, json!({"action": "status"}));
    let server = url["server"].as_str().unwrap_or_default().to_string();
    if !server.is_empty() {
        let r = http
            .post(format!("{server}/v1/teams/events"))
            .json(&json!({}))
            .send()
            .unwrap();
        assert_eq!(r.status().as_u16(), 401);
    }
    w.settle();
    assert_eq!(w.posts().len(), 1);
}

#[test]
fn teams_channels_bridge_both_ways() {
    let (w, link) = World::linked();

    // A message becomes a post, once, however often it's delivered.
    let html = "<p>Launch <strong>plan</strong> for <span itemscope itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Ken K</span></p><p>See <a href=\"https://docs.example.com/p\">here</a></p><attachment id=\"F1\"></attachment>";
    let ken_there = json!([{"type": "mention", "text": "<at>Ken K</at>",
        "mentioned": {"id": "29:Ken K", "name": "Ken K"}}]);
    let root = "1700000000100";
    w.post(
        "history",
        json!([{"id": root, "messageType": "message", "subject": "Launch",
            "from": {"user": {"id": person_id("Mia"), "displayName": "Mia"}},
            "body": {"contentType": "html", "content": html},
            "attachments": [{"id": "F1", "contentType": "reference", "name": "plan.pdf",
                "contentUrl": "https://files.example.com/plan.pdf"}]}]),
    );
    let first = json!({"activity": {"id": root, "timestamp": "2026-12-20T10:00:00Z", "text": "Launch plan",
        "attachments": [{"contentType": "text/html", "content": html}], "entities": ken_there}});
    w.say(first.clone());
    w.say(first);
    let p = w.post_titled("Launch");
    let link_url = format!(
        "https://teams.microsoft.com/l/message/19%3Ageneral%40thread.tacv2/{root}?tenantId={TENANT}&groupId={}&parentMessageId={root}",
        standin::GROUP
    );
    assert_eq!(
        p["card"]["fields"],
        json!([{"label": "Source", "value": "Microsoft Teams"}, {"label": "Channel", "value": "#General"},
            {"label": "From", "value": "Mia"}, {"label": "Link", "value": link_url}])
    );
    let t = w.tree(&p);
    assert_eq!(
        t["body"],
        "Launch **plan** for **Ken K**\n\nSee [here](https://docs.example.com/p)\n\n📎 [plan.pdf](https://files.example.com/plan.pdf)"
    );

    // A reply is a comment; an edit, reactions and a delete follow.
    let reply = w.say(json!({"say": "Looks good", "from": "Ken K", "reply_to": root}));
    let t = w.until("the reply", || {
        Some(w.tree(&p)).filter(|t| t["comments"][0]["body"] == "Looks good")
    });
    assert_eq!(t["comments"][0]["card"]["fields"][2]["value"], "Ken K");
    w.say(json!({"say": "Looks great", "from": "Ken K", "reply_to": root,
        "activity": {"id": reply, "type": "messageUpdate", "channelData": {"eventType": "editMessage"}}}));
    w.until("the edit", || {
        (w.tree(&p)["comments"][0]["body"] == "Looks great").then_some(())
    });
    let react = |what: &str, who: &str| {
        w.say(json!({"from": who, "reply_to": root, "activity": {"type": "messageReaction", "text": null,
            "replyToId": root, what: [{"type": "heart"}]}}));
    };
    let hearts = || w.post_titled("Launch")["reactions"][0]["emoji"] == "❤️";
    react("reactionsAdded", "Mia");
    react("reactionsAdded", "Ken K");
    w.until("a heart", || hearts().then_some(()));
    react("reactionsRemoved", "Mia");
    w.settle();
    assert!(hearts());
    react("reactionsRemoved", "Ken K");
    w.until("no heart", || (!hearts()).then_some(()));

    // A secret is redacted on its way in.
    w.say(json!({"say": format!("Key AKIA{}", "ABCDEFGHIJKLMNOP"), "reply_to": root}));
    w.until("the redacted comment", || {
        let t = w.tree(&p);
        let b = t["comments"][1]["body"].as_str()?.to_string();
        assert!(!b.contains("AKIAABCD"), "{b}");
        Some(())
    });

    // A comment here goes to the thread under its writer's name, after
    // waiting as long as Teams asks, and in order with what follows.
    w.post("fail", json!({"status": 429, "retry_after": 1}));
    ok(&w.aiko, json!({"action": "sync"}));
    let began = Instant::now();
    let c = ok(
        &w.aiko,
        json!({"action": "comment", "post": p["id"], "body": "Ship **today** <at>All</at>"}),
    );
    ok(
        &w.aiko,
        json!({"action": "comment", "post": p["id"], "body": "Second"}),
    );
    let sent = w.did("sent", 2);
    assert!(began.elapsed() >= Duration::from_secs(1));
    assert_eq!(sent[0]["conversation"], format!("{TEAM};messageid={root}"));
    assert_eq!(
        sent[0]["activity"]["text"],
        "**Aiko**\n\nShip **today** &lt;at>All&lt;/at>"
    );
    assert_eq!(sent[1]["activity"]["text"], "**Aiko**\n\nSecond");

    // Were Teams to tell us of our own message, it isn't filed again.
    let ours = sent[0]["id"].as_str().unwrap();
    for from in [json!({"id": format!("28:{CLIENT}")}), json!({})] {
        w.say(
            json!({"say": "Ship today", "reply_to": root, "activity": {"id": ours, "from": from}}),
        );
    }
    w.settle();
    assert_eq!(w.tree(&p)["comments"].as_array().unwrap().len(), 4);

    // Editing and deleting here follow there.
    ok(
        &w.aiko,
        json!({"action": "edit_comment", "comment": c["comment"], "body": "Ship tomorrow"}),
    );
    let up = w.did("updated", 1);
    assert_eq!(up[0]["id"], ours);
    assert_eq!(up[0]["activity"]["text"], "**Aiko**\n\nShip tomorrow");
    ok(&w.aiko, json!({"action": "delete", "target": c["comment"]}));
    assert_eq!(w.did("deleted", 1)[0]["id"], ours);

    // A new post opens a thread, and replies there come back to it. A
    // server trouble is tried again.
    w.post("fail", json!({"status": 503, "times": 2}));
    let mine = ok(
        &w.aiko,
        json!({"action": "post", "space": w.space, "title": "Budget", "body": "Numbers"}),
    );
    let sent = w.did("sent", 3);
    assert_eq!(sent[2]["conversation"], TEAM);
    assert_eq!(
        sent[2]["activity"]["text"],
        "**Aiko**\n\n**Budget**\n\nNumbers"
    );
    let there = sent[2]["id"].as_str().unwrap();
    w.say(json!({"say": "Thanks", "reply_to": there}));
    let t = w.until("the answer", || {
        let t = w.tree(&json!({"id": mine["post"]}));
        (t["comments"][0]["body"] == "Thanks").then_some(t)
    });
    assert_eq!(t["comments"].as_array().unwrap().len(), 1);

    // A delete in Teams is marked; bringing it back clears the mark.
    w.say(
        json!({"activity": {"id": root, "type": "messageDelete", "text": null,
        "channelData": {"eventType": "softDeleteMessage"}}}),
    );
    w.until("the delete", || {
        let x = w.tree(&p);
        (x["body"] == "_Deleted in Microsoft Teams._").then_some(())
    });
    assert_eq!(
        w.post_titled("Launch")["card"]["fields"][0]["value"],
        "Deleted in Microsoft Teams"
    );
    w.say(
        json!({"activity": {"id": root, "type": "messageUpdate", "text": null,
        "channelData": {"eventType": "undeleteMessage"}}}),
    );
    w.until("it's back", || {
        let x = w.tree(&p);
        x["body"]
            .as_str()
            .unwrap()
            .contains("Launch **plan**")
            .then_some(())
    });
    assert_eq!(
        w.post_titled("Launch")["card"]["fields"][0]["label"],
        "Source"
    );

    // The app is taken out of the team: the link says so and nothing goes.
    w.install("remove");
    let l = ok(&w.aiko, json!({"action": "teams_links"}));
    assert!(l[0]["error"].as_str().unwrap().contains("removed"), "{l}");
    assert!(err(&w.aiko, json!({"action": "teams_backfill", "link": link})).contains("removed"));
    ok(
        &w.aiko,
        json!({"action": "comment", "post": mine["post"], "body": "Nobody hears"}),
    );
    // Time for the queue to pass it by before the app is back.
    std::thread::sleep(Duration::from_secs(2));
    w.did("sent", 3);
    w.install("add");
    assert!(ok(&w.aiko, json!({"action": "teams_links"}))[0]["error"].is_null());
    // Found out by a refused send, too.
    w.post(
        "fail",
        json!({"status": 403, "code": "BotNotInConversationRoster"}),
    );
    ok(
        &w.aiko,
        json!({"action": "comment", "post": mine["post"], "body": "Lost"}),
    );
    w.until("the removal", || {
        let l = ok(&w.aiko, json!({"action": "teams_links"}));
        l[0]["error"].is_string().then_some(())
    });
    w.did("sent", 3);
}

#[test]
fn teams_people_and_history() {
    let (w, link) = World::linked();
    // A wrong code links no one, a right one its sender only, once.
    let chat = |text: &str, from: &str| {
        w.say(json!({"say": text, "from": from, "activity": {
            "conversation": {"id": "a:chat", "conversationType": "personal"},
            "channelData": {"team": null, "channel": null}}}));
    };
    chat("BF-AAAA-AAAA", "Ken K");
    let no = w.did("sent", 1);
    assert_eq!(no[0]["conversation"], "a:chat");
    assert!(no[0]["activity"]["text"]
        .as_str()
        .unwrap()
        .contains("didn't work"));
    let code = ok(&w.ken, json!({"action": "teams_link_me"}));
    let code = code["code"].as_str().unwrap().to_string();
    chat(&code.to_lowercase(), "Ken K");
    let yes = w.did("sent", 2);
    assert!(yes[1]["activity"]["text"]
        .as_str()
        .unwrap()
        .contains("@ken"));
    chat(&code, "Mallory");
    let no = w.did("sent", 3);
    assert!(no[2]["activity"]["text"]
        .as_str()
        .unwrap()
        .contains("didn't work"));

    let people = ok(&w.aiko, json!({"action": "teams_people"}));
    let of = |n: &str| {
        people
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == n)
            .cloned()
            .unwrap()
    };
    assert_eq!(of("Ken K")["handle"], "ken");
    assert_eq!(of("Ken K")["user"], person_id("Ken K"));
    assert!(of("Mallory")["account"].is_null());
    err(&w.ken, json!({"action": "teams_people"}));
    let sure = json!({"action": "teams_confirm", "user": person_id("Mallory"), "account": "@aiko"});
    err(&w.ken, sure.clone());
    ok(&w.aiko, sure);
    let mut furnace =
        json!({"action": "teams_confirm", "user": person_id("Mallory"), "account": "@furnace"});
    assert!(err(&w.aiko, furnace.clone()).contains("agent"));
    furnace["account"] = Value::Null;
    ok(&w.aiko, furnace);

    // Linked: his messages name his handle, and mentions reach him.
    w.say(json!({"say": "It's me", "from": "Ken K"}));
    let p = w.post_titled("It's me");
    assert_eq!(p["card"]["fields"][2]["value"], "Ken K (@ken)");
    ok(&w.aiko, json!({"action": "sync"}));
    ok(
        &w.aiko,
        json!({"action": "comment", "post": p["id"], "body": "Hi @ken"}),
    );
    let sent = w.did("sent", 4);
    assert_eq!(sent[3]["activity"]["text"], "**Aiko**\n\nHi <at>Ken K</at>");
    assert_eq!(
        sent[3]["activity"]["entities"][0]["mentioned"]["id"],
        "29:Ken K"
    );

    // History: threads oldest first, without system messages, deleted ones
    // or what we sent ourselves.
    let msg = |id: &str, who: &str, text: &str| {
        json!({"id": id, "messageType": "message", "from": {"user": {"id": person_id(who), "displayName": who}},
            "body": {"contentType": "text", "content": text}})
    };
    let mut q = msg("1600000000200", "Mia", "Newer question");
    let mut a = msg("1600000000300", "Ken K", "An answer");
    a["replyToId"] = q["id"].clone();
    q["replies"] = json!([a]);
    let mut gone = msg("1600000000400", "Mia", "Gone");
    gone["deletedDateTime"] = json!("2026-01-01T00:00:00Z");
    let mut bot = msg("1600000000500", "x", "Ours");
    bot["from"] = json!({"application": {"id": CLIENT, "displayName": "Blastfurnace"}});
    let sys = json!({"id": "1600000000600", "messageType": "systemEventMessage", "body": {}});
    w.post(
        "history",
        json!([
            sys,
            bot,
            gone,
            q,
            msg("1600000000100", "Mia", "Old question")
        ]),
    );
    let back = json!({"action": "teams_backfill", "link": link});
    err(&w.ken, back.clone());
    assert_eq!(
        ok(&w.aiko, back.clone()),
        json!({"posts": 2, "comments": 1, "read": 5, "threads": 1})
    );
    assert_eq!(
        ok(&w.aiko, back),
        json!({"posts": 0, "comments": 0, "read": 5, "threads": 1})
    );
    let t = w.tree(&w.post_titled("Newer question"));
    assert_eq!(t["comments"][0]["body"], "An answer");
    assert_eq!(
        t["comments"][0]["card"]["fields"][2]["value"],
        "Ken K (@ken)"
    );
    // A reply to a thread never seen brings its first message along.
    w.post("history", json!([msg("1500000000100", "Mia", "Long ago")]));
    w.say(json!({"say": "Remember this?", "reply_to": "1500000000100"}));
    let t = w.until("the old thread", || {
        let p = w.posts().into_iter().find(|p| p["title"] == "Long ago")?;
        Some(w.tree(&p)).filter(|t| !t["comments"][0].is_null())
    });
    assert_eq!(t["comments"][0]["body"], "Remember this?");
    // Without it, the reply starts a post that later replies go under.
    w.say(json!({"say": "Orphan", "reply_to": "1400000000100"}));
    w.say(json!({"say": "Follower", "reply_to": "1400000000100"}));
    w.until("the follower", || {
        let p = w.posts().into_iter().find(|p| p["title"] == "Orphan")?;
        (w.tree(&p)["comments"][0]["body"] == "Follower").then_some(())
    });
    w.did("sent", 4);
}
