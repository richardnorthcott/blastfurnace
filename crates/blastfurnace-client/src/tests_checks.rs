// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Run checks end to end (feature `run.checks`): an agent records checks
//! with a (tiny, synthetic) screen recording; verdicts and summaries; the
//! signature verified on read and failing on a tampered record; evidence
//! hashes checked on upload and on download; the video streamed in ranges
//! and through a short-lived link; the video size cap; a review pointing
//! at a moment; the MCP tools; who may record.

use crate::tests::{client, err, ok};
use crate::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// A server with its own data folder and saved admin settings (read at
/// start); answers its address and the server.
fn start_with(settings: Value) -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    store
        .meta_set("admin_settings", &settings.to_string())
        .unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: Some(dir.path().join("data")),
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

fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    start_with(json!({}))
}

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

/// An MP4's first box and some bytes that don't repeat: enough for the
/// server to take it as video/mp4.
fn tiny_video(n: usize, seed: u64) -> Vec<u8> {
    let mut v = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom".to_vec();
    let mut x = seed;
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.push((x >> 24) as u8);
    }
    v
}

fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn checks(c: &Client, run: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "run_checks", "run": run}))
}

fn summary(c: &Client, run: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    let all = ok(c, json!({"action": "runs", "limit": 200}));
    all.as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .map(|r| r["checks_summary"].clone())
        .unwrap_or(Value::Null)
}

#[test]
fn agents_record_checks_with_video_evidence_and_people_review_them() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mia = client(&dir, "mia");
    let builder = client(&dir, "builder");
    let other = client(&dir, "other");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&mia, &url, "mia", false);
    register(&builder, &url, "builder", true);
    register(&other, &url, "other", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("ken", "member"), ("builder", "agent"), ("other", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    let started = ok(
        &aiko,
        json!({"action": "agent_start", "space": space, "ask": "Fix sign-in on iPhone", "agents": ["@builder"]}),
    );
    let post = started["post"].as_str().unwrap().to_string();
    let run = started["runs"][0].as_str().unwrap().to_string();
    for c in [&builder, &other, &ken] {
        ok(c, json!({"action": "sync"}));
    }
    // No checks yet.
    assert_eq!(summary(&aiko, &run)["verdict"], "none");

    // The builder starts a UI check, then finishes it with a recording.
    let started = ok(
        &builder,
        json!({"action": "run_check", "run": run, "name": "Sign-in walkthrough", "kind": "ui",
               "status": "running", "command": "xcrun simctl io booted recordVideo walk.mp4"}),
    );
    let check = started["check"].as_str().unwrap().to_string();
    assert!(check.starts_with("k_"), "{started}");
    let s = summary(&aiko, &run);
    assert_eq!(s["verdict"], "partial", "{s}");
    assert_eq!(s["running"], 1);

    let video = tiny_video(3000, 7);
    let vpath = files.path().join("walk.mp4");
    std::fs::write(&vpath, &video).unwrap();
    ok(
        &builder,
        json!({"action": "run_check", "run": run, "id": check, "name": "Sign-in walkthrough",
               "kind": "ui", "status": "pass", "summary": "Signed in on iPhone 17",
               "evidence": [{"local_file": vpath, "title": "Walkthrough", "duration_ms": 4200,
                             "device": "iPhone 17 simulator",
                             "markers": [{"t_ms": 1200, "label": "Tapped Sign in", "step": 0, "status": "pass"}]}]}),
    );
    // Unit tests through the MCP tool, which is the same action.
    let tools = crate::mcp::tools();
    for t in ["record_check", "attach_evidence", "run_checks", "file_url"] {
        assert!(tools.iter().any(|x| x["name"] == t), "{t}");
    }
    let rc = tools.iter().find(|x| x["name"] == "run_check").unwrap();
    assert_eq!(
        rc["inputSchema"]["required"],
        json!(["run", "name", "kind", "status"])
    );
    let called = crate::mcp::handle(
        &builder,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "record_check", "arguments": {"run": run, "name": "cargo test",
                    "kind": "test", "status": "pass", "command": "cargo test -j2",
                    "counts": {"passed": 41, "failed": 0, "skipped": 2}}}}),
        &Default::default(),
    )
    .unwrap();
    assert_ne!(called["result"]["isError"], true, "{called}");
    // Who asked adds a manual check, skipped: still a pass overall.
    ok(
        &aiko,
        json!({"action": "run_check", "run": run, "name": "Try on a real phone", "kind": "manual", "status": "skipped"}),
    );
    let s = summary(&aiko, &run);
    assert_eq!(
        (
            s["verdict"].as_str(),
            s["pass"].as_u64(),
            s["skipped"].as_u64(),
            s["videos"].as_u64()
        ),
        (Some("pass"), Some(2), Some(1), Some(1)),
        "{s}"
    );

    // Not everyone may record: another agent, a member who isn't on the
    // run, and someone outside the space.
    err(
        &other,
        json!({"action": "run_check", "run": run, "name": "x", "kind": "test", "status": "fail"}),
    );
    err(
        &ken,
        json!({"action": "run_check", "run": run, "name": "x", "kind": "test", "status": "fail"}),
    );
    err(
        &mia,
        json!({"action": "run_check", "run": run, "name": "x", "kind": "test", "status": "fail"}),
    );
    // Bad shapes are refused.
    err(
        &builder,
        json!({"action": "run_check", "run": run, "name": "x", "kind": "vibes", "status": "pass"}),
    );
    err(
        &builder,
        json!({"action": "run_check", "run": run, "name": "x", "kind": "test", "status": "pass",
               "evidence": [{"kind": "url", "url": "javascript:alert(1)"}]}),
    );

    // A member reads them, each verified against its signature.
    let all = checks(&ken, &run);
    assert_eq!(all["verdict"], "pass", "{all}");
    assert_eq!(all["signature_ok"], true);
    assert_eq!(all["checks"].as_array().unwrap().len(), 3);
    assert_eq!(all["evidence_total"], 1);
    let walk = &all["checks"][0];
    assert_eq!(walk["id"], check.as_str());
    assert_eq!(walk["signed_by"]["account"]["handle"], "builder");
    assert!(walk["finished_at"].is_i64());
    let ev = &walk["evidence"][0];
    assert_eq!(ev["kind"], "video");
    assert_eq!(ev["mime"], "video/mp4");
    assert_eq!(ev["sha256"], sha(&video));
    assert_eq!(ev["markers"][0]["label"], "Tapped Sign in");
    let file = ev["file"].as_str().unwrap().to_string();
    assert_eq!(
        all["checks"][1]["counts"],
        json!({"passed": 41, "failed": 0, "skipped": 2})
    );
    // Outside the space, nothing.
    ok(&mia, json!({"action": "sync"}));
    err(&mia, json!({"action": "run_checks", "run": run}));

    // Evidence comes down checked against the signed hash.
    let got = ok(
        &ken,
        json!({"action": "evidence_fetch", "run": run, "check": check, "to": files.path().join("got.mp4")}),
    );
    assert_eq!(got["verified"], true);
    assert_eq!(std::fs::read(files.path().join("got.mp4")).unwrap(), video);
    let e = err(
        &ken,
        json!({"action": "file_download", "file": file, "to": files.path().join("bad.mp4"), "sha256": "0".repeat(64)}),
    );
    assert!(e["error"].as_str().unwrap().contains("SHA-256"), "{e}");
    assert!(!files.path().join("bad.mp4").exists());

    // The host refuses evidence whose hash isn't the uploaded file's.
    let e = err(
        &builder,
        json!({"action": "run_check", "run": run, "name": "Lying", "kind": "ui", "status": "pass",
               "evidence": [{"file": {"id": file, "name": "walk.mp4", "mime": "video/mp4",
                              "size": video.len(), "sha256": "a".repeat(64)}}]}),
    );
    assert!(e["error"].as_str().unwrap().contains("sha256"), "{e}");
    // Mia can't name a file she can't read.
    let mspace = ok(
        &mia,
        json!({"action": "create_space", "name": "Mia's", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let mpost = ok(
        &mia,
        json!({"action": "post", "space": mspace, "title": "Mine", "body": ""}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let mrun = ok(
        &mia,
        json!({"action": "run", "post": mpost, "agent": "mia", "state": "running"}),
    )["run"]
        .as_str()
        .unwrap()
        .to_string();
    err(
        &mia,
        json!({"action": "run_check", "run": mrun, "name": "Stolen", "kind": "ui", "status": "pass",
               "evidence": [{"file": file, "kind": "video"}]}),
    );

    // Streaming for a player: ranges, If-Range, inline, safe headers.
    let token = ken.session().unwrap().unwrap().token;
    let http = crate::tests::http();
    let get = |range: Option<&str>, if_range: Option<&str>| {
        let mut rb = http
            .get(format!("{url}/v1/files/{file}"))
            .bearer_auth(&token);
        if let Some(r) = range {
            rb = rb.header("range", r);
        }
        if let Some(r) = if_range {
            rb = rb.header("if-range", r);
        }
        rb.send().unwrap()
    };
    let r = get(Some("bytes=0-99"), None);
    assert_eq!(r.status().as_u16(), 206);
    let h = r.headers().clone();
    assert_eq!(h["content-range"], format!("bytes 0-99/{}", video.len()));
    assert_eq!(h["accept-ranges"], "bytes");
    assert_eq!(h["content-type"], "video/mp4");
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert!(h["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("inline;"));
    assert!(h["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    assert_eq!(r.bytes().unwrap().as_ref(), &video[..100]);
    let r = get(Some("bytes=2990-"), None);
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(r.bytes().unwrap().as_ref(), &video[2990..]);
    let r = get(Some(&format!("bytes={}-", video.len())), None);
    assert_eq!(r.status().as_u16(), 416);
    assert_eq!(
        r.headers()["content-range"],
        format!("bytes */{}", video.len())
    );
    let etag = format!("\"{}\"", sha(&video));
    assert_eq!(get(Some("bytes=0-9"), Some(&etag)).status().as_u16(), 206);
    let r = get(Some("bytes=0-9"), Some("\"stale\""));
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.bytes().unwrap().len(), video.len());

    // A short-lived link plays without the bearer token.
    let link = ok(&ken, json!({"action": "file_url", "file": file, "ttl": 60}));
    let path = link["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("http://127.0.0.1")
        .to_string();
    assert!(
        path.starts_with(&format!("/v1/files/{file}?exp=")),
        "{path}"
    );
    let r = http
        .get(format!("{url}{path}"))
        .header("range", "bytes=0-9")
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(r.bytes().unwrap().as_ref(), &video[..10]);
    // Changed, it's refused; so is the file without any token.
    let bad = path.replacen("sig=", "sig=00", 1);
    assert_eq!(
        http.get(format!("{url}{bad}"))
            .send()
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    let other_file = path.replacen(&file, "f_other", 1);
    assert_eq!(
        http.get(format!("{url}{other_file}"))
            .send()
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        http.get(format!("{url}/v1/files/{file}"))
            .send()
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    // Mia can't get a link to it.
    err(&mia, json!({"action": "file_url", "file": file}));
    // Links expire.
    let short = ok(&ken, json!({"action": "file_url", "file": file, "ttl": 1}));
    std::thread::sleep(std::time::Duration::from_millis(1300));
    let spath = short["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("http://127.0.0.1")
        .to_string();
    let r = http.get(format!("{url}{spath}")).send().unwrap();
    assert_eq!(r.status().as_u16(), 401);
    assert!(r.text().unwrap().contains("expired"));

    // More evidence on the check: a screenshot.
    let png = {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        v.extend(2u32.to_be_bytes());
        v.extend(2u32.to_be_bytes());
        v.extend([0u8; 40]);
        v
    };
    let ppath = files.path().join("after.png");
    std::fs::write(&ppath, &png).unwrap();
    let added = ok(
        &builder,
        json!({"action": "attach_evidence", "run": run, "check": check, "local_file": ppath, "title": "Signed in"}),
    );
    assert_eq!(added["evidence"], 1);
    let all = checks(&ken, &run);
    assert_eq!(all["checks"][0]["evidence"][1]["kind"], "screenshot");
    assert_eq!(all["evidence_total"], 2);

    // Videos are capped (configurable; 1 MB here).
    srv.with_store(|s| {
        let mut set = blastfurnace_server::admin::saved(s);
        set.insert("video_limit_mb".into(), json!(1));
        s.meta_set("admin_settings", &Value::Object(set).to_string())
    })
    .unwrap();
    let big = files.path().join("long.mp4");
    std::fs::write(&big, tiny_video(1024 * 1024 + 10, 9)).unwrap();
    let e = err(
        &builder,
        json!({"action": "attach_evidence", "run": run, "check": check, "local_file": big}),
    );
    assert!(e["error"].as_str().unwrap().contains("too big"), "{e}");
    // A file that isn't a video of the same size is fine (the upload limit).
    let notes = files.path().join("long.log");
    std::fs::write(&notes, "x".repeat(1024 * 1024 + 10)).unwrap();
    ok(
        &builder,
        json!({"action": "attach_evidence", "run": run, "check": check, "local_file": notes, "kind": "log"}),
    );

    // The builder finishes; the run waits for Aiko with its checks.
    let result = ok(
        &builder,
        json!({"action": "comment", "post": post, "body": "Fixed the keyboard covering the button."}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &builder,
        json!({"action": "run", "run": run, "post": post, "agent": "builder", "state": "done", "result_comment": result}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let inbox = ok(&aiko, json!({"action": "review_inbox"}));
    let row = inbox
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run.as_str())
        .unwrap();
    assert_eq!(row["checks_summary"]["verdict"], "pass", "{row}");
    assert_eq!(row["checks_summary"]["videos"], 1);

    // Sending it back points at a moment in the recording.
    err(
        &aiko,
        json!({"action": "run_review", "run": run, "verdict": "send_back", "note": "x",
               "at": {"check": "k_nope", "evidence": 0, "t_ms": 1}}),
    );
    err(
        &aiko,
        json!({"action": "run_review", "run": run, "verdict": "send_back", "note": "x",
               "at": {"check": check, "evidence": 0, "t_ms": 99_000}}),
    );
    let back = ok(
        &aiko,
        json!({"action": "run_review", "run": run, "verdict": "send_back",
               "note": "The button still jumps here.",
               "at": {"check": check, "evidence": 0, "t_ms": 1200}}),
    );
    let link = format!("blastfurnace://run/{run}?check={check}&evidence=0&t=1200");
    assert_eq!(back["at"]["link"], link.as_str());
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let asked = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == back["request_comment"])
        .map(|c| c["body"].as_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(
        asked.starts_with("@builder The button still jumps here."),
        "{asked}"
    );
    assert!(
        asked.contains(&format!(
            "[Sign-in walkthrough: Walkthrough at 0:01.200]({link})"
        )),
        "{asked}"
    );
    ok(&builder, json!({"action": "sync"}));
    let all = ok(&builder, json!({"action": "runs", "limit": 200}));
    let r = all
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run.as_str())
        .unwrap();
    assert_eq!(r["review"]["state"], "sent_back");
    assert_eq!(r["review"]["point"]["link"], link.as_str());
    assert_eq!(r["review"]["point"]["t_ms"], 1200);

    // A record changed on a device after it arrived no longer verifies:
    // the event's words, or the applied record itself.
    let event = all_event(&ken, &run, &check);
    ken.with_store(|s| {
        s.conn().execute(
            "UPDATE events SET json = replace(json, 'Signed in on iPhone 17', 'Signed in on iPhone 18') WHERE id = ?1",
            [&event],
        )?;
        Ok(())
    })
    .unwrap();
    let all = checks(&ken, &run);
    assert_eq!(all["signature_ok"], false);
    assert_eq!(all["checks"][0]["signature_ok"], false);
    assert_eq!(all["checks"][1]["signature_ok"], true);
    err(
        &ken,
        json!({"action": "evidence_fetch", "run": run, "check": check, "to": files.path().join("x.mp4")}),
    );
    aiko.with_store(|s| {
        s.conn().execute(
            "UPDATE run_checks SET record = replace(record, '\"skipped\"', '\"pass\"'), status = 'pass' WHERE name = 'Try on a real phone'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let all = checks(&aiko, &run);
    assert_eq!(all["signature_ok"], false);
    assert_eq!(all["checks"][2]["signature_ok"], false);
    assert_eq!(all["checks"][0]["signature_ok"], true);
}

/// The event that signed a check, from a device's library.
fn all_event(c: &Client, run: &str, check: &str) -> String {
    let all = checks(c, run);
    all["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == check)
        .unwrap()["event"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn uploads_stream_in_one_request_and_report_the_limit() {
    // A 1 MB request limit: a request bigger than that still streams in.
    let (url, _srv, sd) = start_with(json!({"upload_limit_mb": 1}));
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", false);
    let token = aiko.session().unwrap().unwrap().token;
    let http = crate::tests::http();
    // 2.5 MB in one request: more than one record, taken a record at a time.
    let video = tiny_video(2_500_000, 3);
    let first: Value = http
        .post(format!("{url}/v1/files/uploads"))
        .bearer_auth(&token)
        .body(video[..1000].to_vec())
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(first["stream"], true, "{first}");
    assert_eq!(first["max"], 500u64 * 1024 * 1024);
    let id = first["upload"].as_str().unwrap();
    let more: Value = http
        .post(format!("{url}/v1/files/uploads/{id}?offset=1000"))
        .bearer_auth(&token)
        .body(video[1000..].to_vec())
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(more["size"], video.len(), "{more}");
    // Sent again whole (its answer lost): taken as already there.
    let again: Value = http
        .post(format!("{url}/v1/files/uploads/{id}?offset=1000"))
        .bearer_auth(&token)
        .body(video[1000..].to_vec())
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(again["size"], video.len(), "{again}");
    // A wrong offset is refused.
    let r = http
        .post(format!("{url}/v1/files/uploads/{id}?offset=5"))
        .bearer_auth(&token)
        .body(vec![1u8; 10])
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let done: Value = http
        .post(format!("{url}/v1/files/uploads/{id}/finish"))
        .bearer_auth(&token)
        .json(&json!({"sha256": sha(&video), "name": "walk.mp4"}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(done["file"]["mime"], "video/mp4", "{done}");
    assert_eq!(done["file"]["size"], video.len());
    // Nothing readable on disk.
    let blobs = sd.path().join("data/attachments/blobs");
    for p in std::fs::read_dir(blobs).unwrap().flatten() {
        let b = std::fs::read(p.path()).unwrap();
        assert!(!b.windows(16).any(|w| w == &video[100..116]));
    }
    // Past the upload limit, only a video is kept.
    let notes = vec![b'x'; 1_200_000];
    let one: Value = http
        .post(format!("{url}/v1/files/uploads?name=notes.txt"))
        .bearer_auth(&token)
        .body(notes)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(
        one["error"].as_str().unwrap_or("").contains("too big"),
        "{one}"
    );
    // The client's own upload takes the streaming path too.
    let files = tempfile::tempdir().unwrap();
    let p = files.path().join("big.webm");
    let mut webm = vec![0x1a, 0x45, 0xdf, 0xa3];
    webm.extend(tiny_video(2_000_000, 5));
    std::fs::write(&p, &webm).unwrap();
    let up = ok(&aiko, json!({"action": "file_upload", "local_file": p}));
    assert_eq!(up["file"]["mime"], "video/webm", "{up}");
    assert_eq!(up["file"]["sha256"], sha(&webm));
}
