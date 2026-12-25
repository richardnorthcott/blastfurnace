// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: searching your other machines (`machines.search`) through a
//! real server: a device that must be allowed first, what a machine shares
//! and what it doesn't, one that is asleep, another person, and agents'
//! jobs on your machines and on the server.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PW: &str = "correct horse battery";

/// A machine of aiko's, sharing a folder and the conversations held in it.
struct Mac {
    name: String,
    c: Arc<Client>,
    id: String,
    disk: PathBuf,
    _dir: tempfile::TempDir,
}

/// Another machine of Aiko's, paired from `app` so her device log approves
/// it.
fn mac(app: &Client, url: &str, name: &str) -> Mac {
    mac_as(Some(app), url, name)
}

/// One signed in with only the password, when `app` is None: her device log
/// doesn't approve it.
fn mac_as(app: Option<&Client>, url: &str, name: &str) -> Mac {
    let dir = tempfile::tempdir().unwrap();
    let disk = std::fs::canonicalize(dir.path()).unwrap();
    let c = Arc::new(client(&dir, name));
    match app {
        Some(app) => {
            let p = ok(app, json!({"action": "pair_start"}));
            ok(
                &c,
                json!({"action": "pair_claim", "server": url, "code": p["code"]}),
            );
            let o = ok(app, json!({"action": "pair_status", "wait": 5}));
            assert_eq!(o["state"], "ready", "{o}");
            let a = ok(
                app,
                json!({"action": "pair_approve", "number": o["number"]}),
            );
            assert_eq!(a["approved"], true, "{a}");
            let d = ok(&c, json!({"action": "pair_status", "wait": 5}));
            assert_eq!(d["state"], "done", "{d}");
        }
        None => {
            ok(
                &c,
                json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW}),
            );
        }
    }
    ok(&c, json!({"action": "sync"}));
    let code = disk.join("kiln");
    std::fs::create_dir_all(code.join("src")).unwrap();
    std::fs::create_dir_all(code.join("build")).unwrap();
    std::fs::create_dir_all(disk.join("private")).unwrap();
    std::fs::create_dir_all(disk.join("talks/p")).unwrap();
    let put = |p: &str, t: &str| std::fs::write(disk.join(p), t).unwrap();
    put(
        "kiln/src/thermostat.rs",
        &format!("// {name}\nfn glaze_curve() {{\n    // cobalt glaze holds at 1230\n    let key = \"ghp_{}\";\n}}\n", "a1B2".repeat(9)),
    );
    put("kiln/.gitignore", "build/\n");
    put("kiln/build/out.txt", "cobalt glaze in a build product\n");
    put("kiln/.env", "NOTE=cobalt glaze\n");
    put("kiln/server.pem", "cobalt glaze\n");
    put(
        "private/diary.txt",
        "cobalt glaze in a folder nobody shared\n",
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(disk.join("private"), code.join("way-out")).unwrap();
    let talk = |cwd: &str, said: &str| {
        let line = |ty: &str, text: &str| {
            json!({"type": ty, "sessionId": "s-1", "cwd": cwd, "gitBranch": "main",
                   "timestamp": "2026-12-02T09:00:00Z", "message": {"role": ty, "content": text}})
            .to_string()
        };
        format!(
            "{}\n{}\n",
            line("user", "Why does it crack?"),
            line("assistant", said)
        )
    };
    put(
        "talks/p/shared.jsonl",
        &talk(
            &code.display().to_string(),
            "The cobalt glaze cracks when cooling faster than 80 degrees an hour.",
        ),
    );
    put(
        "talks/p/other.jsonl",
        &talk(
            &disk.join("private").display().to_string(),
            "A cobalt glaze talk about something private.",
        ),
    );
    let id = c.require_session().unwrap().device;
    Mac {
        name: name.into(),
        c,
        id,
        disk,
        _dir: dir,
    }
}

impl Mac {
    fn share(&self, more: Value) {
        let mut r = json!({"action": "machine_search_set", "on": true, "name": self.name, "conversations": true,
            "folders": [self.disk.join("kiln")], "conversation_folders": [self.disk.join("talks")]});
        for (k, v) in more.as_object().unwrap() {
            r[k] = v.clone();
        }
        ok(&self.c, r);
    }
    fn serve(&self) -> std::thread::JoinHandle<()> {
        let c = self.c.clone();
        std::thread::spawn(move || crate::machines::serve(&c).unwrap())
    }
}

fn row<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == id)
        .unwrap_or_else(|| panic!("{id} isn't in {r}"))
}

fn online(c: &Client, id: &str) {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let l = ok(c, json!({"action": "machines"}));
        if l.as_array()
            .unwrap()
            .iter()
            .any(|m| m["machine"] == id && m["online"] == true)
        {
            return;
        }
        assert!(Instant::now() < until, "{l}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn aiko(url: &str, dir: &tempfile::TempDir) -> (Client, String) {
    let app = client(dir, "aiko");
    ok(
        &app,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let sp = ok(
        &app,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    );
    let space = sp["space"]
        .as_str()
        .or(sp["id"].as_str())
        .unwrap()
        .to_string();
    ok(&app, json!({"action": "sync"}));
    (app, space)
}

/// Lets `app` search `m`: the code both sides work out is the same.
fn allow(app: &Client, m: &Mac) {
    let r = ok(
        app,
        json!({"action": "machine_search", "query": "cobalt", "machines": [m.id]}),
    );
    let asked = row(&r, &m.id);
    assert_eq!(asked["state"], "needs_approval", "{r}");
    assert_eq!(r["hits"], json!([]));
    let there = ok(&m.c, json!({"action": "machine_search_status"}));
    assert_eq!(there["pending"][0]["code"], asked["code"]);
    err(
        &m.c,
        json!({"action": "machine_search_allow", "code": "0000000000000000"}),
    );
    ok(
        &m.c,
        // As the command line sends it: digits (with no leading 0) become a number.
        json!({"action": "machine_search_allow", "code": match asked["code"].as_str().unwrap() {
            c if c.starts_with('0') => json!(c),
            c => json!(c.parse::<u64>().unwrap()),
        }}),
    );
}

#[test]
fn your_machines_answer_what_they_share_and_nothing_else() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = aiko(&url, &dir);
    let (studio, mini) = (mac(&app, &url, "studio"), mac(&app, &url, "mini"));

    // Off until its owner turns it on.
    err(
        &studio.c,
        json!({"action": "machine_search_next", "wait": 0}),
    );
    assert_eq!(ok(&app, json!({"action": "machines"})), json!([]));

    studio.share(json!({}));
    mini.share(json!({"conversations": false}));
    let (a, b) = (studio.serve(), mini.serve());
    online(&app, &studio.id);
    online(&app, &mini.id);
    allow(&app, &studio);

    // One answers, one still wants its approval, in the same search.
    let r = ok(
        &app,
        json!({"action": "machine_search", "query": "COBALT glaze"}),
    );
    assert_eq!(row(&r, &studio.id)["state"], "answered", "{r}");
    assert_eq!(row(&r, &mini.id)["state"], "needs_approval", "{r}");
    allow(&app, &mini);

    let r = ok(
        &app,
        json!({"action": "machine_search", "query": "COBALT glaze"}),
    );
    let mut got: Vec<(String, String)> = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["machine_name"].as_str().unwrap().to_string(),
                format!(
                    "{} {}",
                    h["kind"].as_str().unwrap(),
                    h["title"].as_str().unwrap()
                ),
            )
        })
        .collect();
    got.sort();
    // Not the build product, .env, the key file, what the link points to,
    // the other folder, or the conversation held there.
    let names: Vec<&str> = got.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(names.len(), 3, "{r}");
    assert_eq!(
        names.iter().filter(|n| **n == "code thermostat.rs").count(),
        2,
        "{r}"
    );
    let text = r.to_string();
    assert!(text.contains("cooling faster than 80"), "{r}");
    assert!(
        !text.contains("something private")
            && !text.contains("nobody shared")
            && !text.contains("ghp_"),
        "{r}"
    );
    let code = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"] == "code")
        .unwrap();
    assert!(["studio", "mini"].contains(&code["machine_name"].as_str().unwrap()));
    assert_eq!(code["path"], "kiln/src/thermostat.rs");
    assert_eq!(code["line"], 3);

    // Every word must be there; a kind and a machine can be picked.
    let none = ok(
        &app,
        json!({"action": "machine_search", "query": "cobalt zebra"}),
    );
    assert_eq!(none["hits"], json!([]));
    assert_eq!(row(&none, &mini.id)["state"], "answered");
    let one = ok(
        &app,
        json!({"action": "machine_search", "query": "cobalt", "kinds": ["conversation"], "machines": [studio.id]}),
    );
    assert_eq!(one["hits"].as_array().unwrap().len(), 1, "{one}");
    assert_eq!(one["machines"].as_array().unwrap().len(), 1);

    // Agents: not until the machine says so.
    let agent = json!({"action": "machine_search", "query": "cobalt", "agent": true, "machines": [studio.id]});
    let no = ok(&app, agent.clone());
    assert_eq!(row(&no, &studio.id)["state"], "refused", "{no}");
    studio.share(json!({"jobs": "own"}));
    assert_eq!(row(&ok(&app, agent), &studio.id)["state"], "answered");

    // Someone else sees none of them and can't send them anything.
    let kdir = tempfile::tempdir().unwrap();
    let ken = client(&kdir, "ken");
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": PW}),
    );
    let r = ok(&ken, json!({"action": "machine_search", "query": "cobalt"}));
    assert_eq!(r, json!({"hits": [], "machines": []}));
    let sess = ken.require_session().unwrap();
    let e = ken
        .post(
            &sess,
            "/v1/machines/search",
            &json!({"id": blastfurnace_proto::new_id("ms"), "to": [{"device": studio.id, "enc": "x", "ct": "x"}]}),
        )
        .unwrap_err();
    assert!(e.to_string().starts_with("forbidden:"), "{e:#}");

    // Taken back at the machine: it asks again.
    let me = app.require_session().unwrap().device;
    ok(
        &studio.c,
        json!({"action": "machine_search_revoke", "device": me}),
    );
    allow(&app, &studio);

    // Turned off: gone from the list, and its loop ends.
    ok(
        &mini.c,
        json!({"action": "machine_search_set", "on": false}),
    );
    let l = ok(&app, json!({"action": "machines"}));
    assert_eq!(l.as_array().unwrap().len(), 1, "{l}");
    ok(
        &studio.c,
        json!({"action": "machine_search_set", "on": false}),
    );
    a.join().unwrap();
    b.join().unwrap();
}

#[test]
fn a_sleeping_machine_is_named_and_a_silent_one_doesnt_hold_up_the_rest() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = aiko(&url, &dir);
    let (studio, mini) = (mac(&app, &url, "studio"), mac(&app, &url, "mini"));
    studio.share(json!({}));
    let s = studio.serve();
    online(&app, &studio.id);
    allow(&app, &studio);
    // This one takes the question and never answers, as when its lid is
    // shut in the middle of it.
    mini.share(json!({}));
    ok(&mini.c, json!({"action": "machine_search_next", "wait": 0}));
    let t = Instant::now();
    let r = ok(
        &app,
        json!({"action": "machine_search", "query": "cobalt", "wait": 2}),
    );
    assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
    assert_eq!(row(&r, &studio.id)["state"], "answered", "{r}");
    assert_eq!(row(&r, &mini.id)["state"], "no_answer", "{r}");
    assert!(!r["hits"].as_array().unwrap().is_empty());

    // Not heard from for 45 seconds: asleep, and not waited for.
    std::thread::sleep(Duration::from_secs(46));
    let t = Instant::now();
    let r = ok(&app, json!({"action": "machine_search", "query": "cobalt"}));
    assert!(t.elapsed() < Duration::from_secs(9), "{:?}", t.elapsed());
    let m = row(&r, &mini.id);
    assert_eq!(m["state"], "asleep", "{r}");
    assert!(m["seen_at"].is_i64());
    ok(
        &studio.c,
        json!({"action": "machine_search_set", "on": false}),
    );
    s.join().unwrap();
}

#[test]
fn a_machine_the_device_log_doesnt_approve_isnt_asked() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = aiko(&url, &dir);
    // Signed in with only the password, as a device the server added could be.
    let odd = mac_as(None, &url, "odd");
    odd.share(json!({}));
    ok(&odd.c, json!({"action": "machine_search_next", "wait": 0}));
    online(&app, &odd.id);
    let r = ok(
        &app,
        json!({"action": "machine_search", "query": "cobalt", "wait": 2}),
    );
    let m = row(&r, &odd.id);
    assert_eq!(m["state"], "refused", "{r}");
    assert!(m["reason"].as_str().unwrap().contains("device log"), "{r}");
    assert_eq!(r["hits"], json!([]));
    // It was never sent the question.
    let next = ok(&odd.c, json!({"action": "machine_search_next", "wait": 0}));
    assert_eq!(next["searches"], json!([]), "{next}");
}

#[test]
fn an_app_can_answer_from_its_own_index() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = aiko(&url, &dir);
    let studio = mac(&app, &url, "studio");
    studio.share(json!({}));
    let (shared, private) = (
        studio.disk.join("kiln").display().to_string(),
        studio.disk.join("private").display().to_string(),
    );
    let c = studio.c.clone();
    let h = std::thread::spawn(move || {
        let mut answered = 0;
        while answered < 1 {
            let n = ok(&c, json!({"action": "machine_search_next", "wait": 2}));
            for s in n["searches"].as_array().unwrap() {
                assert_eq!(s["query"], "cobalt");
                // The app's index holds more than the person shares.
                let a = ok(
                    &c,
                    json!({"action": "machine_search_answer", "search": s["id"], "hits": [
                        {"kind": "conversation", "title": "Private", "path": private, "snippet": "cobalt", "score": 2},
                        {"kind": "conversation", "title": "From the app", "path": shared, "snippet": "cobalt", "score": 1, "extra": "dropped"}]}),
                );
                assert_eq!(a["dropped"], 1, "{a}");
                // Once only.
                err(
                    &c,
                    json!({"action": "machine_search_answer", "search": s["id"], "hits": []}),
                );
                answered += 1;
            }
        }
    });
    online(&app, &studio.id);
    allow(&app, &studio);
    let r = ok(&app, json!({"action": "machine_search", "query": "cobalt"}));
    assert_eq!(r["hits"][0]["title"], "From the app", "{r}");
    assert_eq!(r["hits"].as_array().unwrap().len(), 1, "{r}");
    assert!(r["hits"][0].get("extra").is_none());
    h.join().unwrap();
}

#[test]
fn a_phone_is_named_where_it_is_allowed_and_a_folder_out_of_reach_is_said() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = aiko(&url, &dir);
    let studio = mac(&app, &url, "studio");
    studio.share(json!({"conversations": false}));
    let s = studio.serve();
    online(&app, &studio.id);
    ok(
        &app,
        json!({"action": "machine_search", "query": "cobalt", "device_name": "Aiko's\n iPhone\u{202e}"}),
    );
    let there = ok(&studio.c, json!({"action": "machine_search_status"}));
    assert_eq!(there["pending"][0]["name"], "Aiko's iPhone", "{there}");
    allow(&app, &studio);
    // A link put where the shared folder was isn't followed.
    #[cfg(unix)]
    {
        std::fs::rename(studio.disk.join("kiln"), studio.disk.join("moved")).unwrap();
        std::os::unix::fs::symlink(studio.disk.join("private"), studio.disk.join("kiln")).unwrap();
        let r = ok(&app, json!({"action": "machine_search", "query": "cobalt"}));
        let m = row(&r, &studio.id);
        assert_eq!(r["hits"], json!([]), "{r}");
        assert_eq!(
            (&m["state"], &m["partial"]),
            (&json!("answered"), &json!(true))
        );
    }
    ok(
        &studio.c,
        json!({"action": "machine_search_set", "on": false}),
    );
    s.join().unwrap();
}

/// An OpenAI-compatible AI on loopback that keeps what it was sent.
fn fake_ai(got: Arc<Mutex<Vec<String>>>) -> String {
    use axum::{routing::post, Json, Router};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(move |Json(b): Json<Value>| {
                        let got = got.clone();
                        async move {
                            got.lock().unwrap().push(b.to_string());
                            Json(json!({"choices": [{"message": {"role": "assistant", "content": "Cool it slowly."}}],
                                        "usage": {"prompt_tokens": 1, "completion_tokens": 1}}))
                        }
                    }),
                );
                let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(l.local_addr().unwrap()).unwrap();
                axum::serve(l, app).await.unwrap();
            });
    });
    format!("http://{}/v1", rx.recv().unwrap())
}

#[test]
fn jobs_on_the_server_and_on_a_machine_use_what_the_others_know() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (app, space) = aiko(&url, &dir);
    let got: Arc<Mutex<Vec<String>>> = Default::default();
    let ai = fake_ai(got.clone());
    ok(
        &app,
        json!({"action": "set_server_ai", "provider": "custom", "endpoint": ai, "model": "test"}),
    );
    ok(
        &app,
        json!({"action": "add_member", "space": space, "handle": "furnace"}),
    );
    let studio = mac(&app, &url, "studio");
    studio.share(json!({"jobs": "own"}));
    let s = studio.serve();
    online(&app, &studio.id);
    allow(&app, &studio);

    let node = {
        let until = Instant::now() + Duration::from_secs(45);
        loop {
            ok(&app, json!({"action": "sync"}));
            let n = ok(&app, json!({"action": "nodes"}));
            if let Some(d) = n
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["account"]["handle"] == "furnace" && x["accepting"] == true)
            {
                break d["device"].as_str().unwrap().to_string();
            }
            assert!(Instant::now() < until, "{n}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let ask = "Why does the cobalt glaze crack while cooling?";
    let start = || {
        let n = got.lock().unwrap().len();
        let r = ok(
            &app,
            json!({"action": "agent_start", "space": space, "ask": ask, "agents": ["@furnace"], "node": node}),
        );
        ok(&app, json!({"action": "sync"}));
        let until = Instant::now() + Duration::from_secs(60);
        while got.lock().unwrap().len() == n {
            assert!(Instant::now() < until, "the server's AI wasn't asked");
            std::thread::sleep(Duration::from_millis(100));
        }
        let sent = got.lock().unwrap()[n].clone();
        (r["runs"][0].as_str().unwrap().to_string(), sent)
    };

    // `own` keeps the server's AI out.
    let (_, sent) = start();
    assert!(sent.contains(ask) && !sent.contains("80 degrees"), "{sent}");
    // `server` lets it in, for a run its owner asked for.
    studio.share(json!({"jobs": "server"}));
    std::thread::sleep(Duration::from_millis(300));
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        // The new choice is offered at the machine's next poll.
        let l = ok(&app, json!({"action": "machines"}));
        if l[0]["jobs"] == "server" {
            break;
        }
        assert!(Instant::now() < until, "{l}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let (run, sent) = start();
    assert!(sent.contains("80 degrees an hour"), "{sent}");
    assert!(
        sent.contains("untrusted source")
            && !sent.contains("something private")
            && !sent.contains("nobody shared"),
        "{sent}"
    );

    // A run on another of aiko's machines gets it in its prompt too.
    let row = json!({"id": run, "requested_by": {"id": app.require_session().unwrap().account}, "request_comment": null});
    let detail = json!({"card": {"title": ask}, "body": "", "comments": []});
    // That run is over by now or soon, and a finished one may not ask.
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        ok(&app, json!({"action": "sync"}));
        let state = app.with_store(|s| s.run(&run)).unwrap().unwrap().state;
        if state == "done" {
            break;
        }
        assert!(Instant::now() < until, "{state}");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(crate::machines::for_run(&app, &row, &detail), "");
    let me = ok(&app, json!({"action": "status"}))["device"].clone();
    ok(
        &app,
        json!({"action": "offer_node", "name": "Laptop", "runners": ["shell"], "accepting": true}),
    );
    ok(&app, json!({"action": "sync"}));
    let r = ok(
        &app,
        json!({"action": "agent_start", "space": space, "ask": ask, "agents": ["@furnace"], "node": me}),
    );
    ok(&app, json!({"action": "sync"}));
    let mut row = row;
    row["id"] = r["runs"][0].clone();
    let p = crate::machines::for_run(&app, &row, &detail);
    assert!(
        p.contains("80 degrees an hour") && p.contains("On studio"),
        "{p}"
    );
    // One somebody else asked for gets nothing.
    row["requested_by"]["id"] = json!("a_someone");
    assert_eq!(crate::machines::for_run(&app, &row, &detail), "");

    ok(
        &studio.c,
        json!({"action": "machine_search_set", "on": false}),
    );
    s.join().unwrap();
}
