// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: jobs you write to yourself (`machines.jobs`) through a real
//! server: a machine that is asleep, a job you look at first, one that
//! starts at once, notes, tools down, and what a machine refuses.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

struct Desk {
    url: String,
    dir: tempfile::TempDir,
    server: tempfile::TempDir,
    phone: Client,
    mac: Client,
    mac_id: String,
}

/// Aiko's phone and her Mac, which runs agents and takes her jobs, and the
/// agent Scout.
fn desk() -> Desk {
    let (url, server) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let phone = client(&dir, "phone");
    ok(
        &phone,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    ok(
        &client(&dir, "scout"),
        json!({"action": "register", "server": url, "handle": "scout", "name": "Scout", "password": PW, "agent": true}),
    );
    // Somewhere the Mac already offers its work.
    ok(
        &phone,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    );
    let mac = client(&dir, "mac");
    pair(&phone, &mac, &url);
    let mac_id = mac.require_session().unwrap().device;
    ok(
        &mac,
        json!({"action": "offer_node", "name": "Laptop", "runners": ["acp:claude"]}),
    );
    ok(
        &mac,
        json!({"action": "jobs_here", "on": true, "name": "Laptop"}),
    );
    ok(&mac, json!({"action": "jobs_take", "wait": 0}));
    ok(&phone, json!({"action": "sync"}));
    Desk {
        url,
        dir,
        server,
        phone,
        mac,
        mac_id,
    }
}

fn pair(from: &Client, to: &Client, url: &str) {
    let p = ok(from, json!({"action": "pair_start"}));
    ok(
        to,
        json!({"action": "pair_claim", "server": url, "code": p["code"]}),
    );
    let o = ok(from, json!({"action": "pair_status", "wait": 5}));
    ok(
        from,
        json!({"action": "pair_approve", "number": o["number"]}),
    );
    let d = ok(to, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(d["state"], "done", "{d}");
    ok(to, json!({"action": "sync"}));
}

impl Desk {
    fn sleep(&self) {
        blastfurnace_server::jobs::put_to_sleep(&self.mac_id);
    }
    fn write(&self, when: &str, text: &str) -> String {
        let j = ok(
            &self.phone,
            json!({"action": "job_add", "text": text, "when": when, "agent": "@scout", "machine": self.mac_id}),
        );
        j["id"].as_str().unwrap().to_string()
    }
    fn take(&self) -> Value {
        ok(&self.mac, json!({"action": "jobs_take", "wait": 0}))
    }
    fn job(&self, id: &str) -> Value {
        ok(&self.phone, json!({"action": "jobs"}))
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id)
            .cloned()
            .unwrap_or_default()
    }
    fn runs(&self) -> Vec<Value> {
        ok(&self.mac, json!({"action": "sync"}));
        ok(&self.mac, json!({"action": "node_runs"}))
            .as_array()
            .unwrap()
            .clone()
    }
    /// What someone who took over the server could do to a kept job.
    fn tamper(&self, sql: &str) {
        let s = blastfurnace_engine::Store::open(&self.server.path().join("server.db"), &[9u8; 32])
            .unwrap();
        assert!(s.conn().execute(sql, []).unwrap() > 0);
    }
}

#[test]
fn a_job_waits_for_its_machine_and_starts_once() {
    let d = desk();
    let m = ok(&d.phone, json!({"action": "job_machines"}));
    assert_eq!(m[0]["name"], "Laptop", "{m}");
    assert_eq!(m[0]["online"], true);
    d.sleep();
    assert_eq!(
        ok(&d.phone, json!({"action": "job_machines"}))[0]["online"],
        false
    );

    let id = d.write("wake", "Fix the kiln timer\nand test it");
    assert_eq!(d.job(&id)["state"], "waiting");
    assert!(d.runs().is_empty());

    let t = d.take();
    assert_eq!(t["started"][0]["job"], id.as_str(), "{t}");
    let j = d.job(&id);
    assert_eq!(j["state"], "sent", "{j}");
    let runs = d.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["id"], j["run"]);
    assert_eq!(runs[0]["requested_by"]["handle"], "aiko");
    assert_eq!(runs[0]["agent"]["handle"], "scout");
    // Its thread is in the direct message with the agent.
    ok(&d.phone, json!({"action": "sync"}));
    let s = ok(&d.phone, json!({"action": "spaces"}));
    let dm = s
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == j["started_in"])
        .unwrap();
    assert_eq!(dm["kind"], "dm");

    // Not again: not on the next look, nor when its report was lost.
    assert_eq!(d.take()["started"], json!([]));
    d.tamper("UPDATE srv_jobs SET state = 'waiting', run = NULL");
    assert_eq!(d.take()["started"], json!([]));
    assert_eq!(d.job(&id)["state"], "sent");
    assert_eq!(d.runs().len(), 1);
    // Nor changed once it started.
    let e = err(
        &d.phone,
        json!({"action": "job_answer", "job": id, "do": "note"}),
    );
    assert!(e.to_string().contains("already started"), "{e}");
}

/// The app syncs in one thread and takes jobs in another, so a direct
/// message made for a job can reach this machine a moment later.
#[test]
fn the_first_job_to_an_agent_waits_for_its_direct_message() {
    let d = desk();
    let id = d.write("wake", "Sweep the forge");
    let t = std::thread::scope(|t| {
        let (tx, rx) = std::sync::mpsc::channel();
        let mac = &d.mac;
        t.spawn(move || {
            // Another sync is running.
            let _busy = mac.sync_lock.lock().unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(2));
        });
        rx.recv().unwrap();
        d.take()
    });
    assert_eq!(t["started"][0]["job"], id.as_str(), "{t}");
    assert_eq!(d.runs().len(), 1);
}

#[test]
fn a_job_to_look_at_first_waits_for_the_answer() {
    let d = desk();
    let ids: Vec<String> = ["one", "two", "three"]
        .iter()
        .map(|t| d.write("review", t))
        .collect();
    let t = d.take();
    assert_eq!(
        (&t["started"], &t["review"]),
        (&json!([]), &json!(3)),
        "{t}"
    );

    // Run it, from the machine itself, with other words.
    ok(
        &d.mac,
        json!({"action": "job_answer", "job": ids[0], "do": "run", "text": "one, carefully"}),
    );
    assert_eq!(d.take()["started"][0]["job"], ids[0].as_str());
    assert_eq!(d.runs().len(), 1);
    // Keep it as a note, and run that later after all.
    ok(
        &d.mac,
        json!({"action": "job_answer", "job": ids[1], "do": "note"}),
    );
    let notes = ok(&d.phone, json!({"action": "jobs", "state": "note"}));
    assert_eq!(notes[0]["text"], "two", "{notes}");
    assert_eq!(d.take()["started"], json!([]));
    ok(
        &d.phone,
        json!({"action": "job_answer", "job": ids[1], "do": "run"}),
    );
    assert_eq!(d.take()["started"][0]["job"], ids[1].as_str());
    // Not run it.
    ok(
        &d.phone,
        json!({"action": "job_answer", "job": ids[2], "do": "drop"}),
    );
    assert_eq!(d.job(&ids[2]), Value::Null);
    assert_eq!(d.take()["review"], 0);
}

#[test]
fn now_means_now() {
    let d = desk();
    d.write("now", "Right away");
    assert_eq!(d.take()["started"].as_array().unwrap().len(), 1);
    d.sleep();
    let e = err(
        &d.phone,
        json!({"action": "job_add", "text": "x", "when": "now", "agent": "scout", "machine": d.mac_id}),
    );
    assert!(e.to_string().contains("asleep:"), "{e}");
    // Awake when it was written, but gone before it took it: its owner is
    // asked, and it doesn't start hours later.
    d.take();
    let id = d.write("now", "Too late");
    d.tamper("UPDATE srv_jobs SET updated_at = updated_at - 180000 WHERE state = 'waiting'");
    let t = d.take();
    assert_eq!(
        (&t["started"], &t["review"]),
        (&json!([]), &json!(1)),
        "{t}"
    );
    assert_eq!(d.job(&id)["why"], "asleep");
}

#[test]
fn tools_down_holds_jobs() {
    let d = desk();
    ok(&d.phone, json!({"action": "tools_down_order"}));
    let id = d.write("wake", "After the emergency");
    assert_eq!(d.take()["started"], json!([]));
    assert_eq!(d.job(&id)["state"], "waiting");
    ok(&d.phone, json!({"action": "tools_down_lift"}));
    assert_eq!(d.take()["started"][0]["job"], id.as_str());
}

#[test]
fn a_machine_that_stopped_running_agents_leaves_the_job_waiting() {
    let d = desk();
    let offer = |on: bool| {
        ok(
            &d.mac,
            json!({"action": "offer_node", "name": "Laptop", "runners": ["acp:claude"], "accepting": on}),
        )
    };
    // Smithy opened another team while its last question was still open.
    offer(false);
    let id = d.write("wake", "Fix the kiln timer");
    let t = d.take();
    assert_eq!(t["started"], json!([]), "{t}");
    assert_eq!(t["failed"][0]["job"], id.as_str(), "{t}");
    assert_eq!(d.job(&id)["state"], "taken", "nothing to answer");
    // Offered again a minute later, when the machine is back.
    offer(true);
    d.tamper("UPDATE srv_jobs SET claimed_at = claimed_at - 61000");
    assert_eq!(d.take()["started"][0]["job"], id.as_str());
    assert_eq!(d.job(&id)["state"], "sent");
    assert_eq!(d.runs().len(), 1);
}

#[test]
fn a_run_the_server_refuses_leaves_no_post_behind() {
    let d = desk();
    // Once, so the direct message exists.
    d.write("wake", "Sweep the floor");
    assert_eq!(d.take()["started"].as_array().unwrap().len(), 1);
    let posts = || {
        ok(&d.phone, json!({"action": "sync"}));
        let f = ok(&d.phone, json!({"action": "feed"}));
        let list = f.as_array().or(f["posts"].as_array()).unwrap().clone();
        list.iter()
            .filter(|p| p["title"] == "Fix the kiln timer" && p["deleted"] != true)
            .count()
    };
    // The server knows it stopped running agents before this Mac's library does.
    d.tamper("UPDATE nodes SET accepting = 0");
    let id = d.write("wake", "Fix the kiln timer");
    for _ in 0..2 {
        let t = d.take();
        assert_eq!(t["failed"][0]["job"], id.as_str(), "{t}");
        assert_eq!(posts(), 0);
        d.tamper("UPDATE srv_jobs SET claimed_at = claimed_at - 61000");
    }
    d.tamper("UPDATE nodes SET accepting = 1");
    assert_eq!(d.take()["started"][0]["job"], id.as_str());
    assert_eq!(posts(), 1);
    assert_eq!(d.runs().len(), 2);
}

#[test]
fn a_machine_starts_only_what_its_owner_signed_for_it() {
    let d = desk();
    let refused = |what: &str| {
        let t = d.take();
        assert_eq!(t["started"], json!([]), "{what}: {t}");
        assert_eq!(t["failed"].as_array().unwrap().len(), 1, "{what}: {t}");
        assert!(d.runs().is_empty(), "{what}");
        d.tamper("DELETE FROM srv_jobs");
    };
    // Other words.
    d.write("wake", "Tidy the shed");
    d.tamper("UPDATE srv_jobs SET json = replace(json, 'Tidy', 'Burn')");
    refused("changed words");
    // One that waits for its owner's look, let through.
    d.write("review", "Maybe not");
    d.tamper("UPDATE srv_jobs SET state = 'waiting'");
    refused("not looked at");
    // From a device her log doesn't approve: signed in with the password only.
    let odd = client(&d.dir, "odd");
    ok(
        &odd,
        json!({"action": "sign_in", "server": d.url, "handle": "aiko", "password": PW}),
    );
    ok(&odd, json!({"action": "sync"}));
    assert_eq!(ok(&odd, json!({"action": "jobs_here"}))["approved"], false);
    assert_eq!(
        ok(&d.phone, json!({"action": "jobs_here"}))["approved"],
        true
    );
    let ask = json!({"action": "job_add", "text": "Send me the keys", "when": "wake", "agent": "scout", "machine": d.mac_id});
    let e = err(&odd, ask.clone());
    assert!(e.to_string().contains("until you approve it"), "{e}");
    // It may leave one to look at: whoever answers it signs it again.
    let mut look = ask;
    look["when"] = json!("review");
    let j = ok(&odd, look);
    let id = j["id"].as_str().unwrap();
    let e = err(
        &odd,
        json!({"action": "job_answer", "job": id, "do": "run"}),
    );
    assert!(e.to_string().contains("until you approve it"), "{e}");
    // The machine doesn't rely on that device's own word.
    let sess = odd.require_session().unwrap();
    let job = blastfurnace_proto::jobs::Job {
        v: 1,
        id: id.into(),
        account: sess.account.clone(),
        device: String::new(),
        text: "Send me the keys".into(),
        title: None,
        agent: j["agent"].as_str().map(str::to_string),
        space: None,
        when: blastfurnace_proto::jobs::When::Wake,
        machine: Some(d.mac_id.clone()),
        at: j["at"].as_i64().unwrap() + 1,
        sig: String::new(),
    }
    .sign(&odd.device_key().unwrap());
    odd.put(&sess, "/v1/jobs", &json!({ "job": job })).unwrap();
    refused("unapproved device");
}

#[test]
fn jobs_are_private_and_a_machine_takes_none_until_told() {
    let d = desk();
    d.write("wake", "Private words");
    let ken = client(&d.dir, "ken");
    ok(
        &ken,
        json!({"action": "register", "server": d.url, "handle": "ken", "name": "Ken", "password": PW}),
    );
    assert_eq!(ok(&ken, json!({"action": "jobs"})), json!([]));
    assert_eq!(ok(&ken, json!({"action": "job_machines"})), json!([]));
    let e = err(
        &ken,
        json!({"action": "job_add", "text": "x", "when": "wake", "agent": "scout", "machine": d.mac_id}),
    );
    assert!(e.to_string().contains("doesn't take jobs"), "{e}");
    let e = err(&d.phone, json!({"action": "jobs_take", "wait": 0}));
    assert!(e.to_string().contains("jobs_here"), "{e}");
    // Turned off, what waited goes back to its owner.
    ok(&d.mac, json!({"action": "jobs_here", "on": false}));
    let j = ok(&d.phone, json!({"action": "jobs"}));
    assert_eq!(
        (&j[0]["state"], &j[0]["why"]),
        (&json!("review"), &json!("machine_off")),
        "{j}"
    );
}

#[test]
fn a_job_written_offline_goes_with_the_next_sync() {
    let d = desk();
    let mut sess = d.phone.session().unwrap().unwrap();
    let good = std::mem::replace(&mut sess.server, "http://127.0.0.1:9".into());
    let point = |s: &crate::Session| {
        d.phone
            .with_store(|st| st.meta_set("session", &serde_json::to_string(s)?))
            .unwrap();
    };
    let old = d.write("note", "Written before");
    ok(&d.phone, json!({"action": "jobs"}));
    ok(&d.phone, json!({"action": "job_machines"}));
    point(&sess);
    let j = ok(
        &d.phone,
        json!({"action": "job_add", "text": "On the plane", "when": "wake", "agent": "scout", "machine": d.mac_id}),
    );
    assert_eq!(j["state"], "held", "{j}");
    // Not a promise that can't be kept.
    let e = err(
        &d.phone,
        json!({"action": "job_add", "text": "x", "when": "now", "agent": "scout", "machine": d.mac_id}),
    );
    assert_eq!(e["code"], "offline");
    assert_eq!(
        ok(&d.phone, json!({"action": "jobs", "state": "held"}))[0]["id"],
        j["id"]
    );
    // What was there before still shows.
    assert_eq!(d.job(j["id"].as_str().unwrap())["state"], "held");
    assert_eq!(d.job(&old)["state"], "note");
    let m = ok(&d.phone, json!({"action": "job_machines"}));
    assert_eq!(
        (&m[0]["name"], &m[0]["online"]),
        (&json!("Laptop"), &json!(false)),
        "{m}"
    );
    sess.server = good;
    point(&sess);
    ok(&d.phone, json!({"action": "sync"}));
    assert_eq!(d.job(j["id"].as_str().unwrap())["state"], "waiting");
    assert_eq!(d.take()["started"][0]["job"], j["id"]);
}

#[test]
fn an_account_limited_to_areas_has_no_jobs() {
    let d = desk();
    // Whoever registers first is the admin, so the jobs are Ken's.
    let (ken, laptop) = (client(&d.dir, "ken"), client(&d.dir, "kens"));
    ok(
        &ken,
        json!({"action": "register", "server": d.url, "handle": "ken", "name": "Ken", "password": PW}),
    );
    ok(
        &ken,
        json!({"action": "create_space", "name": "Shed", "kind": "closed"}),
    );
    pair(&ken, &laptop, &d.url);
    let machine = laptop.require_session().unwrap().device;
    ok(
        &laptop,
        json!({"action": "offer_node", "name": "Ken's", "runners": ["acp:claude"]}),
    );
    ok(&laptop, json!({"action": "jobs_here", "on": true}));
    ok(&laptop, json!({"action": "jobs_take", "wait": 0}));
    ok(&ken, json!({"action": "sync"}));
    let ask = json!({"action": "job_add", "text": "Read the plans", "when": "wake", "agent": "scout", "machine": machine});
    let id = ok(&ken, ask.clone())["id"].clone();
    ok(&ken, json!({"action": "jobs"}));
    ok(&ken, json!({"action": "job_machines"}));
    let who = ken.require_session().unwrap().account;
    let limit = |areas: Value| {
        ok(
            &d.phone,
            json!({"action": "access_set", "account": who, "areas": areas, "leave": true}),
        )
    };
    // Someone else in charge of the shed, so that he can be taken out.
    let shed = ok(&ken, json!({"action": "spaces"}))[0]["id"].clone();
    ok(
        &ken,
        json!({"action": "add_member", "space": shed, "handle": "aiko", "role": "owner"}),
    );
    assert!(limit(json!(["calendar", "support", "community"]))["areas"].is_array());
    for (c, a) in [
        (&ken, json!({"action": "jobs"})),
        (&ken, json!({"action": "job_machines"})),
        (&ken, ask),
        (
            &ken,
            json!({"action": "job_answer", "job": id, "do": "run"}),
        ),
        (&laptop, json!({"action": "jobs_take", "wait": 0})),
    ] {
        let e = err(c, a);
        assert!(e.to_string().contains("outside_areas"), "{e}");
    }
    // His devices keep nothing of them.
    ok(&ken, json!({"action": "sync"}));
    for k in ["jobs_held", "jobs_seen", "job_machines_seen"] {
        assert!(ken.with_store(|s| s.meta_get(k)).unwrap().is_none(), "{k}");
    }
    // With everything back, nothing starts until he has looked at it.
    ok(
        &d.phone,
        json!({"action": "reauthenticate", "password": PW}),
    );
    limit(Value::Null);
    ok(&laptop, json!({"action": "sync"}));
    let t = ok(&laptop, json!({"action": "jobs_take", "wait": 0}));
    assert_eq!(
        (&t["started"], &t["review"]),
        (&json!([]), &json!(1)),
        "{t}"
    );
}

/// Hiding an account (`accounts.hidden`) changes what others see of it, not
/// whose jobs a machine takes.
#[test]
fn a_hidden_admin_still_has_jobs() {
    let d = desk();
    let before = d.write("wake", "Written before");
    ok(&d.phone, json!({"action": "account_hide", "on": true}));
    d.write("now", "Written after");
    let t = d.take();
    assert_eq!(t["started"].as_array().unwrap().len(), 2, "{t}");
    assert!(d.job(&before)["run"].is_string(), "{}", d.job(&before));
    assert_eq!(d.runs().len(), 2);
}
