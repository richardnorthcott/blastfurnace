// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Checks of what a community needs from Slack and Discord: voice rooms,
//! custom roles, auto-mod and polls, and the everyday chat features kept
//! by the server (pins, status, scheduled messages, link previews, read
//! receipts and space exports). Each runs only when the server advertises
//! its feature; each makes its own space so it doesn't depend on another.

use super::*;
use blastfurnace_proto::perms::PollResults;

/// A new closed space of A's with B in it as `role`.
fn space_with_b(c: &mut Ctx, role: Role) -> Result<(User, User, String)> {
    let a = c.a()?;
    let b = c.b()?;
    let space = new_id("s");
    c.accept(&a, &a.ev(&space, space_op(SpaceKind::Closed)), "a space")?;
    c.accept(
        &a,
        &a.ev(&space, member_op(&b.account, role)),
        "adding the second account",
    )?;
    Ok((a, b, space))
}

/// A post by `u` in `space`; answers its id.
fn post_by(c: &mut Ctx, u: &User, space: &str, title: &str) -> Result<String> {
    let p = new_id("p");
    c.accept(u, &u.ev(space, post_op(&p, title, None)), "a post")?;
    Ok(p)
}

pub(super) fn checks(c: &mut Ctx) {
    voice(c);
    roles(c);
    polls(c);
    chat(c);
}

fn voice(c: &mut Ctx) {
    const F: Option<&str> = Some("voice");
    c.check(
        "voice.signal",
        "8.8",
        "Two members join a voice room and a signalling message reaches only the one it is for",
        F,
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let room = c
                .http
                .post(
                    "/v1/voice/rooms",
                    Some(&a.token),
                    &json!({"space": space, "name": "Conformance room"}),
                )?
                .ok()?;
            let id = room["id"]
                .as_str()
                .context("the room object has an id")?
                .to_string();
            ensure!(room["space"] == space.as_str(), "the room names its space: {room}");
            // Outsiders don't see the space's rooms.
            c.http
                .post(
                    &format!("/v1/voice/rooms/{id}/join"),
                    None,
                    &json!({}),
                )?
                .error(&[401])?;
            let ja = c
                .http
                .post(&format!("/v1/voice/rooms/{id}/join"), Some(&a.token), &json!({}))?
                .ok()?;
            let sa = ja["session"].as_str().context("a join answers a session")?.to_string();
            let after = ja["after"].as_i64().context("a join answers after")?;
            ensure!(ja["peers"].is_array(), "a join answers peers: {ja}");
            ensure!(ja["ice"]["ice_servers"].is_array(), "a join answers ice: {ja}");
            let jb = c
                .http
                .post(&format!("/v1/voice/rooms/{id}/join"), Some(&b.token), &json!({}))?
                .ok()?;
            let sb = jb["session"].as_str().context("a join answers a session")?.to_string();
            ensure!(
                jb["peers"].as_array().is_some_and(|p| p.iter().any(|x| x == a.account.as_str())),
                "the second joiner's peers name the first: {jb}"
            );
            let data = json!({"sdp": "v=0 conformance"});
            let r = c
                .http
                .post(
                    &format!("/v1/voice/rooms/{id}/signal"),
                    Some(&b.token),
                    &json!({"session": sb, "to": a.account, "type": "offer", "data": data}),
                )?
                .ok()?;
            ensure!(r["seq"].is_i64(), "a signal answers its seq: {r}");
            c.http
                .post(
                    &format!("/v1/voice/rooms/{id}/signal"),
                    Some(&b.token),
                    &json!({"session": sb, "to": a.account, "type": "joined", "data": {}}),
                )?
                .error(&[400])?;
            c.http
                .post(
                    &format!("/v1/voice/rooms/{id}/signal"),
                    Some(&b.token),
                    &json!({"session": "vs_not-a-session", "to": a.account, "type": "offer", "data": {}}),
                )?
                .error(&[400, 403, 404, 409, 410])?;
            let poll = c
                .http
                .get(
                    &format!("/v1/voice/rooms/{id}/signal?session={sa}&after={after}&wait=0"),
                    Some(&a.token),
                )?
                .ok()?;
            let msgs = poll["messages"].as_array().context("a poll answers messages")?;
            ensure!(
                poll["next"].is_i64() && poll["reset"].is_boolean() && poll["room"].is_object(),
                "a poll answers next, reset and room: {poll}"
            );
            ensure!(
                msgs.iter().any(|m| m["type"] == "offer"
                    && m["from"] == b.account.as_str()
                    && m["to"] == a.account.as_str()
                    && m["data"] == data),
                "the offer reached the one it was for: {poll}"
            );
            // The sender doesn't get its own private message back.
            let pb = c
                .http
                .get(
                    &format!("/v1/voice/rooms/{id}/signal?session={sb}&after={after}&wait=0"),
                    Some(&b.token),
                )?
                .ok()?;
            ensure!(
                !pb["messages"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|x| x["type"] == "offer")),
                "a private message isn't sent back to its sender: {pb}"
            );
            for (u, s) in [(&a, &sa), (&b, &sb)] {
                c.http
                    .post(
                        &format!("/v1/voice/rooms/{id}/leave"),
                        Some(&u.token),
                        &json!({"session": s}),
                    )?
                    .ok()?;
            }
            // A guest isn't let in unless the room allows guests.
            c.accept(&a, &a.ev(&space, member_op(&b.account, Role::Guest)), "making B a guest")?;
            c.http
                .post(&format!("/v1/voice/rooms/{id}/join"), Some(&b.token), &json!({}))?
                .error(&[403])?;
            pass()
        },
    );
    c.check(
        "voice.ice",
        "8.8",
        "GET /v1/voice/ice answers RTCIceServer-shaped servers; TURN usernames are expiry:account",
        F,
        |c| {
            let a = c.a()?;
            c.http.get("/v1/voice/ice", None)?.error(&[401])?;
            let v = c.http.get("/v1/voice/ice", Some(&a.token))?.ok()?;
            let servers = v["ice_servers"]
                .as_array()
                .context("ice_servers is a list")?;
            for s in servers {
                let urls_ok = match &s["urls"] {
                    Value::String(u) => !u.is_empty(),
                    Value::Array(us) => !us.is_empty() && us.iter().all(Value::is_string),
                    _ => false,
                };
                ensure!(
                    urls_ok,
                    "each server has urls, a string or a list of them: {s}"
                );
                if let Some(u) = s["username"].as_str() {
                    let (exp, acct) = u
                        .split_once(':')
                        .context("a TURN username is expiry:account")?;
                    ensure!(
                        exp.parse::<i64>().is_ok_and(|e| e > now_ms() / 1000),
                        "a TURN username starts with a future expiry in Unix seconds: {u}"
                    );
                    ensure!(acct == a.account, "a TURN username names the caller: {u}");
                    ensure!(
                        s["credential"].is_string(),
                        "a TURN server has a credential: {s}"
                    );
                }
            }
            pass()
        },
    );
}

fn roles(c: &mut Ctx) {
    c.check(
        "roles.deny-enforced",
        "6.12",
        "A custom role that denies post.create stops its holder posting; taking it away lets them again",
        Some("roles"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let role = "cf-quiet";
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::RoleSet {
                        role: role.into(),
                        name: "Quiet".into(),
                        color: None,
                        position: Some(10),
                        mentionable: false,
                        allow: vec![],
                        deny: vec!["post.create".into()],
                        removed: false,
                    },
                ),
                "a custom role",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(
                    &space,
                    Op::RoleSet {
                        role: "cf-bad".into(),
                        name: "Bad".into(),
                        color: None,
                        position: Some(10),
                        mentionable: false,
                        allow: vec!["no.such.permission".into()],
                        deny: vec![],
                        removed: false,
                    },
                ),
                "a role naming an unknown permission",
            )?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::RoleAssign {
                        account: b.account.clone(),
                        role: role.into(),
                        on: true,
                    },
                ),
                "giving the role",
            )?;
            let p = new_id("p");
            c.refuse_signed(
                &b,
                &b.ev(&space, post_op(&p, "Not allowed", None)),
                "a post by the role's holder",
            )?;
            let mine = post_by(c, &a, &space, "Still open for comments")?;
            c.accept(
                &b,
                &b.ev(&space, comment_op(&new_id("c"), &mine, None, "Comments are still allowed")),
                "a comment by the role's holder",
            )?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::RoleAssign {
                        account: b.account.clone(),
                        role: role.into(),
                        on: false,
                    },
                ),
                "taking the role away",
            )?;
            c.accept(&b, &b.ev(&space, post_op(&p, "Allowed again", None)), "the same post")?;
            pass()
        },
    );
    c.check(
        "automod.keyword",
        "8.8",
        "An auto-mod keyword rule blocks a member's post with an automod: error and lets others in",
        Some("automod"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            c.http
                .put(
                    &format!("/v1/spaces/{space}/automod"),
                    Some(&b.token),
                    &json!({"enabled": true, "rules": []}),
                )?
                .error(&[403])?;
            c.http
                .put(
                    &format!("/v1/spaces/{space}/automod"),
                    Some(&a.token),
                    &json!({"enabled": true, "rules": [
                        {"id": "words", "kind": "keyword", "action": "block", "words": ["cfblockedword"]}]}),
                )?
                .ok()?;
            let p = new_id("p");
            let e = c.refuse_signed(
                &b,
                &b.ev(
                    &space,
                    Op::PostCreate {
                        post: p.clone(),
                        title: "Hello".into(),
                        body: "This says cfblockedword in it".into(),
                        post_type: PostType::Discussion,
                        no_bump: false,
                        card: None,
                    },
                ),
                "a post with a blocked word",
            )?;
            ensure!(e.starts_with("automod"), "the error starts automod:, got {e}");
            c.accept(&b, &b.ev(&space, post_op(&p, "A clean post", None)), "a clean post")?;
            pass()
        },
    );
}

fn polls(c: &mut Ctx) {
    c.check(
        "polls.vote-once",
        "5.18",
        "A later vote replaces the voter's earlier one, signed or anonymous",
        Some("polls"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let post = post_by(c, &a, &space, "Lunch?")?;
            let poll_set = |poll: &str, anonymous: bool| Op::PollSet {
                poll: poll.into(),
                post: post.clone(),
                question: "Lunch?".into(),
                options: vec!["Ramen".into(), "Soba".into()],
                multi: false,
                anonymous,
                closes_at: None,
                results: PollResults::Always,
                closed: false,
            };
            let vote = |poll: &str, choice: u8| Op::PollVote {
                poll: poll.into(),
                choices: vec![choice],
            };
            let signed = new_id("q");
            c.accept(&a, &a.ev(&space, poll_set(&signed, false)), "a poll")?;
            c.refuse_signed(
                &b,
                &b.ev(
                    &space,
                    Op::PollVote {
                        poll: signed.clone(),
                        choices: vec![0, 1],
                    },
                ),
                "two choices in a single-choice poll",
            )?;
            c.accept(&b, &b.ev(&space, vote(&signed, 0)), "a vote")?;
            c.accept(&b, &b.ev(&space, vote(&signed, 1)), "a changed vote")?;
            let v = c
                .http
                .get(&format!("/v1/polls/{signed}"), Some(&a.token))?
                .ok()?;
            ensure!(v["voters"] == 1, "one voter, however often they vote: {v}");
            ensure!(
                v["tally"] == json!([0, 1]),
                "only the latest vote counts: {v}"
            );

            let anon = new_id("q");
            c.accept(
                &a,
                &a.ev(&space, poll_set(&anon, true)),
                "an anonymous poll",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, vote(&anon, 0)),
                "a signed vote in an anonymous poll",
            )?;
            for choice in [0, 1] {
                c.http
                    .post(
                        &format!("/v1/polls/{anon}/vote"),
                        Some(&b.token),
                        &json!({"choices": [choice]}),
                    )?
                    .ok()?;
            }
            let v = c
                .http
                .get(&format!("/v1/polls/{anon}"), Some(&a.token))?
                .ok()?;
            ensure!(v["voters"] == 1, "one voter in the anonymous poll: {v}");
            ensure!(
                v["tally"] == json!([0, 1]),
                "only the latest anonymous vote counts: {v}"
            );
            ensure!(
                !v.to_string().contains(&b.account),
                "an anonymous poll's answer doesn't name its voters: {v}"
            );
            pass()
        },
    );
}

fn chat(c: &mut Ctx) {
    c.check(
        "pins.members",
        "8.8",
        "Members pin and unpin posts; guests and people outside the space can't",
        Some("pins"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let post = post_by(c, &a, &space, "Pin me")?;
            let r = c
                .http
                .post("/v1/pins", Some(&b.token), &json!({"target": post}))?
                .ok()?;
            ensure!(
                r["pinned"] == true && r["space"] == space.as_str() && r["target"] == post.as_str(),
                "a pin answers {{space, target, pinned}}: {r}"
            );
            let list = c
                .http
                .get(&format!("/v1/spaces/{space}/pins"), Some(&a.token))?
                .ok()?;
            ensure!(
                list.as_array().is_some_and(|l| l
                    .iter()
                    .any(|p| p["target"] == post.as_str() && p["pinned_by"].is_string())),
                "the space's pins list it: {list}"
            );
            c.accept(
                &a,
                &a.ev(&space, member_op(&b.account, Role::Guest)),
                "making B a guest",
            )?;
            c.http
                .post(
                    "/v1/pins",
                    Some(&b.token),
                    &json!({"target": post, "on": false}),
                )?
                .error(&[403])?;
            let other = new_id("s");
            c.accept(
                &a,
                &a.ev(&other, space_op(SpaceKind::Closed)),
                "a second space",
            )?;
            let hidden = post_by(c, &a, &other, "Not B's to pin")?;
            c.http
                .post("/v1/pins", Some(&b.token), &json!({"target": hidden}))?
                .error(&[403, 404])?;
            c.http
                .post(
                    "/v1/pins",
                    Some(&a.token),
                    &json!({"target": post, "on": false}),
                )?
                .ok()?;
            let list = c
                .http
                .get(&format!("/v1/spaces/{space}/pins"), Some(&a.token))?
                .ok()?;
            ensure!(
                list == json!([]),
                "an unpinned post leaves the list: {list}"
            );
            pass()
        },
    );
    c.check(
        "pins.mine",
        "8.8",
        "A personal pin is seen only by the one who pinned it, and drops out when they lose access",
        Some("pins.mine"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let post = post_by(c, &a, &space, "Mine to keep")?;
            let r = c
                .http
                .post(
                    "/v1/pins",
                    Some(&b.token),
                    &json!({"target": post, "mine": true}),
                )?
                .ok()?;
            ensure!(
                r["pinned"] == true && r["mine"] == true && r["space"] == space.as_str(),
                "a personal pin answers {{space, target, pinned, mine}}: {r}"
            );
            let list = c.http.get("/v1/pins/mine", Some(&b.token))?.ok()?;
            ensure!(
                list.as_array().is_some_and(|l| l
                    .iter()
                    .any(|p| p["target"] == post.as_str() && p["space"] == space.as_str())),
                "B's own pins list it: {list}"
            );
            let theirs = c.http.get("/v1/pins/mine", Some(&a.token))?.ok()?;
            ensure!(theirs == json!([]), "A doesn't see B's pin: {theirs}");
            let shared = c
                .http
                .get(&format!("/v1/spaces/{space}/pins"), Some(&a.token))?
                .ok()?;
            ensure!(
                shared == json!([]),
                "the space's pins don't change: {shared}"
            );
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::MemberRemove {
                        account: b.account.clone(),
                    },
                ),
                "removing B",
            )?;
            let gone = c
                .http
                .get(&format!("/v1/pins/mine?space={space}"), Some(&b.token))?
                .ok()?;
            ensure!(
                gone == json!([]),
                "a pin B can no longer read is left out: {gone}"
            );
            pass()
        },
    );
    c.check(
        "status.set",
        "8.8",
        "PUT /v1/status sets a status others read; do not disturb shows as presence dnd",
        Some("status"),
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let r = c
                .http
                .put(
                    "/v1/status",
                    Some(&b.token),
                    &json!({"emoji": "🔥", "text": "Checking conformance", "dnd_minutes": 5}),
                )?
                .ok()?;
            ensure!(
                r["text"] == "Checking conformance" && r["presence"] == "dnd",
                "the answer is the new status: {r}"
            );
            c.http
                .put(
                    "/v1/status",
                    Some(&b.token),
                    &json!({"text": "x".repeat(101)}),
                )?
                .error(&[400])?;
            let all = c
                .http
                .get(&format!("/v1/status?handles={}", b.handle), Some(&a.token))?
                .ok()?;
            let one = all
                .as_array()
                .and_then(|l| l.iter().find(|s| s["account"] == b.account.as_str()))
                .context("the status list has the person asked for")?;
            ensure!(
                one["text"] == "Checking conformance" && one["emoji"] == "🔥",
                "others read the status: {one}"
            );
            ensure!(one["dnd_until"].is_i64(), "dnd_until is set: {one}");
            let r = c
                .http
                .put(
                    "/v1/status",
                    Some(&b.token),
                    &json!({"clear": true, "dnd_minutes": 0}),
                )?
                .ok()?;
            ensure!(
                r["text"] == "" && matches!(r["presence"].as_str(), Some("active" | "away")),
                "clearing ends the status and do not disturb: {r}"
            );
            pass()
        },
    );
    c.check(
        "scheduled.cancel",
        "8.8",
        "A post signed for later waits on the server until its time; cancelling it means it never goes out",
        Some("scheduled"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let post = new_id("p");
            let mut e = Event::new(&space, &a.account, &a.device, post_op(&post, "Later", None));
            e.ts = now_ms() + 120_000;
            let ev = e.sign(&a.key);
            let r = c
                .http
                .post("/v1/scheduled", Some(&a.token), &json!({"event": ev}))?
                .ok()?;
            ensure!(
                r["id"] == ev.id.as_str() && r["state"] == "pending" && r["at"] == ev.event.ts,
                "the answer is the waiting message: {r}"
            );
            let soon = Event::new(&space, &a.account, &a.device, post_op(&new_id("p"), "Now", None))
                .sign(&a.key);
            c.http
                .post("/v1/scheduled", Some(&a.token), &json!({"event": soon}))?
                .error(&[400])?;
            let mut e = Event::new(&space, &a.account, &a.device, post_op(&new_id("p"), "Not mine", None));
            e.ts = now_ms() + 120_000;
            c.http
                .post("/v1/scheduled", Some(&b.token), &json!({"event": e.sign(&a.key)}))?
                .error(&[400, 403])?;
            let list = c.http.get("/v1/scheduled", Some(&a.token))?.ok()?;
            ensure!(
                list.as_array()
                    .is_some_and(|l| l.iter().any(|x| x["id"] == ev.id.as_str() && x["state"] == "pending")),
                "the list has it, waiting: {list}"
            );
            c.http
                .send("DELETE", &format!("/v1/scheduled/{}", ev.id), Some(&b.token), None, &[])?
                .error(&[404])?;
            c.http
                .send("DELETE", &format!("/v1/scheduled/{}", ev.id), Some(&a.token), None, &[])?
                .ok()?;
            c.http
                .send("DELETE", &format!("/v1/scheduled/{}", ev.id), Some(&a.token), None, &[])?
                .error(&[404])?;
            let list = c.http.get("/v1/scheduled", Some(&a.token))?.ok()?;
            ensure!(
                !list.as_array()
                    .is_some_and(|l| l.iter().any(|x| x["id"] == ev.id.as_str() && x["state"] == "pending")),
                "a cancelled message isn't waiting: {list}"
            );
            pass()
        },
    );
    c.check(
        "unfurl.private",
        "8.8",
        "POST /v1/unfurl refuses links into private networks, other schemes and anonymous callers",
        Some("unfurl"),
        |c| {
            let a = c.a()?;
            c.http
                .post("/v1/unfurl", None, &json!({"url": "https://example.com/"}))?
                .error(&[401])?;
            for url in [
                "http://127.0.0.1/",
                "http://10.0.0.1/",
                "http://192.168.1.1/",
                "http://169.254.169.254/latest/meta-data/",
                "http://[::1]/",
                "http://localhost/",
                "file:///etc/passwd",
                "ftp://example.com/",
            ] {
                c.http
                    .post("/v1/unfurl", Some(&a.token), &json!({"url": url}))?
                    .error(&[400, 403, 422])
                    .with_context(|| format!("unfurling {url}"))?;
            }
            pass()
        },
    );
    c.check(
        "receipts.default-off",
        "8.8",
        "Read receipts are off in a new space and show no readers; only managers turn them on",
        Some("receipts"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            let post = post_by(c, &a, &space, "Who read this?")?;
            let st = c
                .http
                .get(&format!("/v1/spaces/{space}/receipts"), Some(&a.token))?
                .ok()?;
            ensure!(
                st["on"] == false && st["shown"] == false,
                "a new space has read receipts off: {st}"
            );
            let r = c
                .http
                .get(&format!("/v1/receipts?post={post}"), Some(&a.token))?
                .ok()?;
            ensure!(
                r["readers"] == json!([]),
                "no readers are shown while off: {r}"
            );
            c.http
                .put(
                    &format!("/v1/spaces/{space}/receipts"),
                    Some(&b.token),
                    &json!({"on": true}),
                )?
                .error(&[403])?;
            pass()
        },
    );
    c.check(
        "space_export.job",
        "8.8",
        "POST /v1/exports starts a job only its maker can read, in the documented shape",
        Some("space_export"),
        |c| {
            let (a, b, space) = space_with_b(c, Role::Member)?;
            post_by(c, &a, &space, "Exported")?;
            c.http
                .post(
                    "/v1/exports",
                    Some(&b.token),
                    &json!({"space": space, "scope": "space"}),
                )?
                .error(&[403])?;
            let r = c
                .http
                .post(
                    "/v1/exports",
                    Some(&a.token),
                    &json!({"space": space, "scope": "space"}),
                )?
                .ok()?;
            let id = r["export"]
                .as_str()
                .context("the answer names the export")?
                .to_string();
            ensure!(r["state"] == "queued", "a new export is queued: {r}");
            let deadline = Instant::now() + Duration::from_secs(30);
            let job = loop {
                let j = c
                    .http
                    .get(&format!("/v1/exports/{id}"), Some(&a.token))?
                    .ok()?;
                let state = j["state"].as_str().unwrap_or_default().to_string();
                ensure!(
                    matches!(
                        state.as_str(),
                        "queued" | "running" | "done" | "failed" | "expired"
                    ),
                    "state is queued, running, done, failed or expired: {j}"
                );
                if state != "queued" && state != "running" {
                    break j;
                }
                ensure!(
                    Instant::now() < deadline,
                    "the export didn't finish in 30 seconds"
                );
                std::thread::sleep(Duration::from_millis(250));
            };
            for k in [
                "export",
                "space",
                "scope",
                "state",
                "error",
                "size",
                "digest",
                "created_at",
                "expires_at",
                "download",
            ] {
                ensure!(job.get(k).is_some(), "a job has {k}: {job}");
            }
            ensure!(
                job["export"] == id.as_str() && job["space"] == space.as_str(),
                "the job is the one asked for: {job}"
            );
            c.http
                .get(&format!("/v1/exports/{id}"), Some(&b.token))?
                .error(&[404])?;
            c.http
                .get(&format!("/v1/exports/{id}/download"), Some(&b.token))?
                .error(&[404])?;
            if job["state"] == "done" {
                ensure!(
                    job["download"] == format!("/v1/exports/{id}/download").as_str(),
                    "a finished job names its download: {job}"
                );
                let d = c
                    .http
                    .get(&format!("/v1/exports/{id}/download"), Some(&a.token))?;
                ensure!(d.status == 200, "the maker downloads it, got {}", d.status);
                ensure!(
                    d.header("content-type").starts_with("application/zip"),
                    "the download is a ZIP"
                );
                ensure!(d.text.starts_with("PK"), "the download is a ZIP file");
            }
            pass()
        },
    );
}
