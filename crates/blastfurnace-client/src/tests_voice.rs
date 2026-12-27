// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Voice rooms, huddles and stages end to end: a real server and people
//! signalling through it. No media and no SFU are involved: the SFU's
//! address points nowhere and its keys are made up here.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

fn space_with(owner: &Client, people: &[(&str, &str)]) -> String {
    let space = ok(
        owner,
        json!({"action": "create_space", "name": "Osaka office", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in people {
        ok(
            owner,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    space
}

fn poll(c: &Client, room: &str) -> Vec<Value> {
    let v = ok(c, json!({"action": "voice_poll", "room": room, "wait": 0}));
    v["messages"].as_array().unwrap().clone()
}

fn of_type<'a>(msgs: &'a [Value], t: &str) -> Vec<&'a Value> {
    msgs.iter().filter(|m| m["type"] == t).collect()
}

fn id_of(c: &Client) -> String {
    c.session().unwrap().unwrap().account
}

fn now_s() -> i64 {
    blastfurnace_proto::now_ms() / 1000
}

/// Checks an HS256 JWT with `secret` and returns its claims.
fn jwt_claims(token: &str, secret: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["alg"], "HS256");
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
    m.verify_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap())
        .expect("signed with the SFU secret");
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap()
}

#[test]
fn voice_room_mesh_signalling_permissions_and_presence() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let gus = client(&dir, "gus");
    let mai = client(&dir, "mai");
    let scribe = client(&dir, "scribe");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&gus, &url, "gus", false);
    register(&mai, &url, "mai", false);
    register(&scribe, &url, "scribe", true);
    let space = space_with(
        &aiko,
        &[("ken", "member"), ("gus", "guest"), ("scribe", "agent")],
    );
    let (aiko_id, ken_id) = (id_of(&aiko), id_of(&ken));

    // Only space admins make rooms.
    err(
        &ken,
        json!({"action": "voice_room_create", "space": space, "name": "Lounge"}),
    );
    let room = ok(
        &aiko,
        json!({"action": "voice_room_create", "space": space, "name": "Lounge"}),
    );
    assert_eq!(room["kind"], "voice");
    assert_eq!(room["media"], "mesh");
    let room = room["id"].as_str().unwrap().to_string();

    // Two members join; the second sees the first as a peer.
    let a = ok(&aiko, json!({"action": "voice_join", "room": room}));
    assert_eq!(a["media"], "mesh");
    assert_eq!(a["peers"], json!([]));
    assert!(a["sfu"].is_null());
    let k = ok(&ken, json!({"action": "voice_join", "room": room}));
    assert_eq!(k["peers"], json!([aiko_id]));
    assert_eq!(k["participant"]["role"], "speaker");

    // Offer, answer and ICE go through the room, each to its one peer.
    ok(
        &ken,
        json!({"action": "voice_signal", "room": room, "to": aiko_id, "type": "offer",
               "data": {"sdp": "v=0 offer from ken"}}),
    );
    let msgs = poll(&aiko, &room);
    assert_eq!(of_type(&msgs, "joined")[0]["from"], ken_id);
    let offer = of_type(&msgs, "offer");
    assert_eq!(offer.len(), 1);
    assert_eq!(offer[0]["from"], ken_id);
    assert_eq!(offer[0]["data"]["sdp"], "v=0 offer from ken");
    ok(
        &aiko,
        json!({"action": "voice_signal", "room": room, "to": ken_id, "type": "answer",
               "data": {"sdp": "v=0 answer from aiko"}}),
    );
    ok(
        &aiko,
        json!({"action": "voice_signal", "room": room, "to": ken_id, "type": "ice",
               "data": {"candidate": "candidate:1 1 udp 2122260223 192.0.2.1 54400 typ host", "sdpMid": "0"}}),
    );
    let msgs = poll(&ken, &room);
    assert_eq!(
        of_type(&msgs, "answer")[0]["data"]["sdp"],
        "v=0 answer from aiko"
    );
    assert_eq!(of_type(&msgs, "ice").len(), 1);
    // Nobody gets their own or others' private messages back.
    assert!(of_type(&msgs, "offer").is_empty());
    assert!(of_type(&poll(&aiko, &room), "answer").is_empty());
    // Unknown types, unknown peers and oversized data are refused.
    err(
        &ken,
        json!({"action": "voice_signal", "room": room, "to": aiko_id, "type": "chat", "data": {}}),
    );
    err(
        &ken,
        json!({"action": "voice_signal", "room": room, "to": "a_nobody", "type": "ice", "data": {}}),
    );
    err(
        &ken,
        json!({"action": "voice_signal", "room": room, "to": aiko_id, "type": "offer",
               "data": {"sdp": "x".repeat(40 * 1024)}}),
    );

    // A guest and someone outside the space are refused.
    let e = err(&gus, json!({"action": "voice_join", "room": room}));
    assert_eq!(e["code"], "forbidden", "{e}");
    let e = err(&mai, json!({"action": "voice_join", "room": room}));
    assert!(e["error"].as_str().unwrap().contains("not found"), "{e}");

    // Mute, hand and video are seen by the other side.
    ok(
        &ken,
        json!({"action": "voice_state", "room": room, "muted": true, "hand": true, "video": true}),
    );
    let msgs = poll(&aiko, &room);
    let st = of_type(&msgs, "state");
    let last = st.last().unwrap();
    assert_eq!(last["data"]["account"], ken_id);
    assert_eq!(last["data"]["muted"], true);
    assert_eq!(last["data"]["hand"], true);
    assert_eq!(last["data"]["video"], true);
    // Speaking while muted doesn't show.
    let me = ok(
        &ken,
        json!({"action": "voice_state", "room": room, "speaking": true}),
    );
    assert_eq!(me["speaking"], false);

    // Who is in which room shows in the space, for the web view too.
    let rooms = ok(&ken, json!({"action": "voice_rooms", "space": space}));
    assert_eq!(
        rooms[0]["live"]["participants"].as_array().unwrap().len(),
        2
    );
    let token = aiko.session().unwrap().unwrap().token;
    let view: Value = crate::tests::http()
        .get(format!("{url}/v1/view/spaces"))
        .bearer_auth(&token)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(view["voice"][0]["room"], room);
    assert_eq!(view["voice"][0]["count"], 2);
    let feed: Value = crate::tests::http()
        .get(format!("{url}/v1/view/feed?space={space}"))
        .bearer_auth(&token)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(feed["voice"][0]["name"], "Lounge");
    // Mai sees nothing of it.
    assert_eq!(ok(&mai, json!({"action": "voice_rooms"})), json!([]));

    // Agents stay out unless the room lets them listen.
    let e = err(&scribe, json!({"action": "voice_join", "room": room}));
    assert!(e["error"].as_str().unwrap().contains("agents"), "{e}");
    ok(
        &aiko,
        json!({"action": "voice_room_update", "room": room, "allow_agents": true}),
    );
    let s = ok(&scribe, json!({"action": "voice_join", "room": room}));
    assert_eq!(s["participant"]["role"], "listener");
    assert_eq!(s["participant"]["muted"], true);
    err(
        &scribe,
        json!({"action": "voice_state", "room": room, "muted": false}),
    );
    // Turning agents away again lets the listener go.
    ok(
        &aiko,
        json!({"action": "voice_room_update", "room": room, "allow_agents": false}),
    );
    let e = err(
        &scribe,
        json!({"action": "voice_poll", "room": room, "wait": 0}),
    );
    assert!(e["error"].as_str().unwrap().starts_with("gone"), "{e}");

    // Signalling is rate limited per participant: at most 10 in a 10-second
    // window that started when they joined. On a slow machine that window
    // can end partway through, so allow for a second one.
    ok(
        &aiko,
        json!({"action": "voice_settings", "signal_rate": 10}),
    );
    let mut refused = None;
    for i in 0..25 {
        let out: Value = serde_json::from_str(&ken.call_json(
            &json!({"action": "voice_signal", "room": room, "to": aiko_id, "type": "ice", "data": {"n": i}})
                .to_string(),
        ))
        .unwrap();
        if out["ok"] != true {
            refused = Some((i, out));
            break;
        }
    }
    let (i, out) = refused.expect("refused at some point");
    assert!(i <= 20, "{i}");
    assert!(
        out["error"].as_str().unwrap().contains("slow down"),
        "{out}"
    );

    // A locked room takes nobody new; leaving and rejoining needs unlocking.
    ok(
        &aiko,
        json!({"action": "voice_room_update", "room": room, "locked": true}),
    );
    ok(&ken, json!({"action": "voice_leave", "room": room}));
    let e = err(&ken, json!({"action": "voice_join", "room": room}));
    assert!(e["error"].as_str().unwrap().contains("locked"), "{e}");
    ok(&aiko, json!({"action": "voice_leave", "room": room}));
    assert!(ok(&aiko, json!({"action": "voice_room", "room": room}))["live"].is_null());
}

#[test]
fn stage_speakers_audience_sfu_tokens_turn_and_recordings() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let rin = client(&dir, "rin");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&rin, &url, "rin", false);
    let space = space_with(&aiko, &[("ken", "member"), ("rin", "member")]);
    let (aiko_id, ken_id, rin_id) = (id_of(&aiko), id_of(&ken), id_of(&rin));

    // The admin points the server at an SFU (nothing listens there) and a
    // TURN server. The keys are made up for the test.
    let api_key = format!("TEST{}", "KEY");
    let api_secret = format!("test-secret-{}", "0123456789");
    let turn_secret = format!("turn-secret-{}", "abcdefgh");
    err(
        &ken,
        json!({"action": "voice_settings", "sfu_url": "ws://127.0.0.1:9"}),
    );
    let st = ok(
        &aiko,
        json!({"action": "voice_settings", "sfu_url": "ws://127.0.0.1:9", "sfu_api_key": api_key,
               "sfu_api_secret": api_secret, "stun": ["stun:stun.example.test:3478"],
               "turn": ["turn:turn.example.test:3478?transport=udp"], "turn_secret": turn_secret,
               "turn_ttl": 600}),
    );
    assert_eq!(st["sfu_ready"], true);
    assert_eq!(st["sfu_secret_set"], true);
    assert!(st.get("sfu_api_secret").is_none(), "{st}");

    // TURN credentials: expiry:account, base64 HMAC-SHA1 of it, 10 minutes.
    let ice = ok(&ken, json!({"action": "voice_ice"}));
    let user = ice["username"].as_str().unwrap();
    let (exp, who) = user.split_once(':').unwrap();
    assert_eq!(who, ken_id);
    let exp: i64 = exp.parse().unwrap();
    assert!((exp - now_s() - 600).abs() <= 5, "{exp}");
    assert_eq!(ice["expires_at"], exp);
    let mut m = Hmac::<sha1::Sha1>::new_from_slice(turn_secret.as_bytes()).unwrap();
    m.update(user.as_bytes());
    assert_eq!(ice["password"], STANDARD.encode(m.finalize().into_bytes()));
    assert_eq!(
        ice["ice_servers"][0]["urls"][0],
        "stun:stun.example.test:3478"
    );
    assert_eq!(ice["ice_servers"][1]["username"], user);
    assert_eq!(ice["ice_servers"][1]["credential"], ice["password"]);

    let room = ok(
        &aiko,
        json!({"action": "voice_room_create", "space": space, "name": "Town hall", "kind": "stage",
               "recording_consent": true}),
    );
    assert_eq!(room["media"], "sfu");
    let room = room["id"].as_str().unwrap().to_string();

    // Recording needs the person's yes before joining.
    let e = err(&ken, json!({"action": "voice_join", "room": room}));
    assert!(e["error"].as_str().unwrap().contains("consent"), "{e}");
    // The audience joins unable to speak; the token says so too.
    let k = ok(
        &ken,
        json!({"action": "voice_join", "room": room, "consent": true}),
    );
    assert_eq!(k["participant"]["role"], "audience");
    assert_eq!(k["media"], "sfu");
    assert_eq!(k["sfu"]["kind"], "livekit");
    assert_eq!(k["sfu"]["url"], "ws://127.0.0.1:9");
    let c = jwt_claims(k["sfu"]["token"].as_str().unwrap(), &api_secret);
    assert_eq!(c["iss"], api_key);
    assert_eq!(c["sub"], ken_id);
    assert_eq!(c["name"], "ken");
    assert_eq!(c["video"]["room"], format!("bf_{room}"));
    assert_eq!(c["video"]["roomJoin"], true);
    assert_eq!(c["video"]["canSubscribe"], true);
    assert_eq!(c["video"]["canPublish"], false);
    assert_eq!(c["video"]["roomAdmin"], false);
    assert!(c["exp"].as_i64().unwrap() > c["nbf"].as_i64().unwrap());
    assert!((c["nbf"].as_i64().unwrap() - now_s()).abs() <= 5);
    let e = err(
        &ken,
        json!({"action": "voice_state", "room": room, "muted": false}),
    );
    assert!(e["error"].as_str().unwrap().contains("ask to speak"), "{e}");
    err(
        &ken,
        json!({"action": "voice_state", "room": room, "screen": true}),
    );

    // The moderator joins as a speaker, with the SFU's admin right.
    let a = ok(
        &aiko,
        json!({"action": "voice_join", "room": room, "consent": true, "as": "speaker"}),
    );
    assert_eq!(a["participant"]["role"], "speaker");
    let c = jwt_claims(a["sfu"]["token"].as_str().unwrap(), &api_secret);
    assert_eq!(c["video"]["roomAdmin"], true);
    assert_eq!(
        c["video"]["canPublishSources"],
        json!(["camera", "microphone", "screen_share", "screen_share_audio"])
    );
    // Members can't moderate.
    err(
        &ken,
        json!({"action": "voice_moderate", "room": room, "do": "invite", "account": ken_id}),
    );

    // Request to speak: Ken asks, Aiko sees the queue and brings him up.
    ok(
        &ken,
        json!({"action": "voice_stage", "room": room, "do": "request"}),
    );
    let msgs = poll(&aiko, &room);
    assert_eq!(
        of_type(&msgs, "queue").last().unwrap()["data"]["queue"],
        json!([ken_id])
    );
    let v = ok(&aiko, json!({"action": "voice_room", "room": room}));
    assert_eq!(v["live"]["audience"], 1);
    assert_eq!(v["live"]["speakers"], 1);
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "invite", "account": "ken"}),
    );
    // Ken's new token arrives through the channel; now he may speak.
    let msgs = poll(&ken, &room);
    let tok = of_type(&msgs, "token");
    assert_eq!(tok.len(), 1);
    assert_eq!(tok[0]["to"], ken_id);
    let c = jwt_claims(tok[0]["data"]["token"].as_str().unwrap(), &api_secret);
    assert_eq!(c["video"]["canPublish"], true);
    ok(
        &ken,
        json!({"action": "voice_state", "room": room, "muted": false, "speaking": true}),
    );
    // A moderator's mute holds until they lift it.
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "mute", "account": ken_id}),
    );
    let e = err(
        &ken,
        json!({"action": "voice_state", "room": room, "muted": false}),
    );
    assert!(e["error"].as_str().unwrap().contains("moderator"), "{e}");
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "unmute", "account": ken_id}),
    );
    ok(
        &ken,
        json!({"action": "voice_state", "room": room, "muted": false}),
    );
    // Back to the audience: muted, and can't unmute.
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "audience", "account": ken_id}),
    );
    err(
        &ken,
        json!({"action": "voice_state", "room": room, "muted": false}),
    );

    // An invitation without a request waits for Rin to accept it.
    ok(
        &rin,
        json!({"action": "voice_join", "room": room, "consent": true}),
    );
    err(
        &rin,
        json!({"action": "voice_stage", "room": room, "do": "accept"}),
    );
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "invite", "account": rin_id}),
    );
    let msgs = poll(&rin, &room);
    assert_eq!(of_type(&msgs, "invited").len(), 1);
    let v = ok(
        &rin,
        json!({"action": "voice_stage", "room": room, "do": "accept"}),
    );
    let rin_p = v["live"]["participants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["account"] == rin_id)
        .unwrap()
        .clone();
    assert_eq!(rin_p["role"], "speaker");

    // Kick with a ban: Rin's channel ends and she can't come back.
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "ban", "account": rin_id}),
    );
    let e = err(
        &rin,
        json!({"action": "voice_poll", "room": room, "wait": 0}),
    );
    assert!(e["error"].as_str().unwrap().starts_with("gone"), "{e}");
    let e = err(
        &rin,
        json!({"action": "voice_join", "room": room, "consent": true}),
    );
    assert!(e["error"].as_str().unwrap().contains("banned"), "{e}");
    ok(
        &aiko,
        json!({"action": "voice_moderate", "room": room, "do": "unban", "account": rin_id}),
    );
    ok(
        &rin,
        json!({"action": "voice_join", "room": room, "consent": true}),
    );

    // The SFU reports a finished recording through its signed webhook.
    let body = json!({"event": "egress_ended", "id": "EV_1", "createdAt": now_s(),
                      "egressInfo": {"egressId": "EG_1", "roomName": format!("bf_{room}"),
                                     "fileResults": [{"location": "https://files.example.test/townhall.mp4"}]}})
    .to_string();
    let sum = STANDARD.encode(Sha256::digest(body.as_bytes()));
    let sign = |claims: Value, secret: &str| -> String {
        let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let b = URL_SAFE_NO_PAD.encode(claims.to_string());
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(format!("{h}.{b}").as_bytes());
        format!(
            "{h}.{b}.{}",
            URL_SAFE_NO_PAD.encode(m.finalize().into_bytes())
        )
    };
    let http = crate::tests::http();
    let forged = sign(json!({"iss": api_key, "sha256": sum}), "not-the-secret");
    let r = http
        .post(format!("{url}/v1/voice/sfu/webhook"))
        .header("authorization", forged)
        .header("content-type", "application/webhook+json")
        .body(body.clone())
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let good = sign(
        json!({"iss": api_key, "nbf": now_s() - 5, "exp": now_s() + 600, "sha256": sum}),
        &api_secret,
    );
    let r = http
        .post(format!("{url}/v1/voice/sfu/webhook"))
        .header("authorization", good)
        .header("content-type", "application/webhook+json")
        .body(body)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let v = ok(&ken, json!({"action": "voice_room", "room": room}));
    assert_eq!(
        v["recordings"][0]["url"],
        "https://files.example.test/townhall.mp4"
    );
    assert!(of_type(&poll(&ken, &room), "recording").len() == 1);
    let _ = aiko_id;
}

#[test]
fn huddles_post_cards_with_duration_and_participants() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    let space = space_with(&aiko, &[("ken", "member")]);

    // A huddle on the space: @furnace posts a live card with a Join button.
    let h = ok(&aiko, json!({"action": "huddle_start", "space": space}));
    assert_eq!(h["kind"], "huddle");
    let room = h["id"].as_str().unwrap().to_string();
    let card_post = h["card_post"].as_str().expect("a card post").to_string();
    // Starting again gives the same live huddle.
    let again = ok(&ken, json!({"action": "huddle_start", "space": space}));
    assert_eq!(again["id"], room);
    assert_eq!(again["existing"], true);
    ok(&ken, json!({"action": "sync"}));
    let t = ok(&ken, json!({"action": "tree", "post": card_post}));
    let card = &t["card"]["card"];
    assert_eq!(card["kind"], "huddle");
    assert_eq!(card["fields"][0]["value"], "Live");
    assert_eq!(card["actions"][0]["action"], "voice_join");
    // Ken joins from the card's button; Aiko joins too.
    let k = ok(
        &ken,
        json!({"action": "card_action", "target": card_post, "id": "join"}),
    );
    assert_eq!(k["media"], "mesh");
    ok(&aiko, json!({"action": "voice_join", "room": room}));
    // The last one out ends it; the card says who was there and how long.
    ok(&ken, json!({"action": "voice_leave", "room": room}));
    ok(&aiko, json!({"action": "voice_leave", "room": room}));
    let v = ok(&aiko, json!({"action": "voice_room", "room": room}));
    assert!(v["ended_at"].is_i64(), "{v}");
    err(&ken, json!({"action": "voice_join", "room": room}));
    ok(&ken, json!({"action": "sync"}));
    let t = ok(&ken, json!({"action": "tree", "post": card_post}));
    let card = &t["card"]["card"];
    assert_eq!(card["fields"][0]["value"], "Ended");
    let field = |name: &str| {
        card["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == name)
            .map(|f| f["value"].as_str().unwrap().to_string())
    };
    assert_eq!(field("Participants").as_deref(), Some("ken, aiko"));
    assert_eq!(field("Duration").as_deref(), Some("under a minute"));
    assert!(card["actions"].is_null() || card["actions"] == json!([]));
    assert!(
        t["body"]
            .as_str()
            .unwrap()
            .contains("Huddle with ken and aiko"),
        "{}",
        t["body"]
    );

    // A huddle on a post: the cards are comments on it.
    let post = ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Launch plan"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&ken, json!({"action": "sync"}));
    let h = ok(&ken, json!({"action": "huddle_start", "post": post}));
    let room2 = h["id"].as_str().unwrap().to_string();
    assert_ne!(room2, room);
    assert_eq!(h["post"], post);
    ok(&ken, json!({"action": "voice_join", "room": room2}));
    // Only its starter or an admin ends it.
    ok(&aiko, json!({"action": "voice_join", "room": room2}));
    ok(&ken, json!({"action": "huddle_end", "room": room2}));
    let e = err(
        &aiko,
        json!({"action": "voice_poll", "room": room2, "wait": 0}),
    );
    assert!(e["error"].as_str().unwrap().starts_with("gone"), "{e}");
    ok(&ken, json!({"action": "sync"}));
    let t = ok(&ken, json!({"action": "tree", "post": post}));
    let cards: Vec<&Value> = t["comments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["card"]["kind"] == "huddle")
        .collect();
    assert_eq!(cards.len(), 2, "{t}");
    assert_eq!(cards[0]["card"]["fields"][0]["value"], "Live");
    assert_eq!(cards[1]["card"]["fields"][0]["value"], "Ended");
    assert!(cards[1]["body"].as_str().unwrap().contains("ken and aiko"));
}
