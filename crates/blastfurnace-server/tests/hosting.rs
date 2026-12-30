// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Several teams on one server (`src/hosting.rs`), with the real program:
//! kept apart, started and stopped with the main server, backed up,
//! removed, and sharing one HTTPS port by name.

#![cfg(unix)]

use blastfurnace_proto::DeviceKey;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROGRAM: &str = env!("CARGO_BIN_EXE_blastfurnace-server");
const PASSWORD: &str = "a long test password";

struct Host {
    dir: tempfile::TempDir,
    child: Child,
    url: String,
    port: u16,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

fn free_port() -> u16 {
    // Teams take the ports after the main one, so tests stay far apart.
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let base = 20_000 + (std::process::id() % 200) as u16 * 60 + n * 12;
    (base..)
        .find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
        .unwrap()
}

fn start(dir: &Path, port: u16, args: &[String], env: &[(String, String)]) -> Child {
    Command::new(PROGRAM)
        .arg("--data")
        .arg(dir.join("data"))
        .args([
            "serve",
            "--name",
            "Main",
            "--tailscale",
            "off",
            "--no-bonjour",
        ])
        .args(["--listen", &format!("127.0.0.1:{port}")])
        .args(args)
        .env("HOME", dir)
        .env_remove("BLASTFURNACE_BACKUP_DIR")
        .env_remove("BLASTFURNACE_BACKUP_KEY_PLACE")
        .env("BLASTFURNACE_SECRET_OF_THE_HOST", "not for teams")
        .envs(env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn until<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let t = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t.elapsed() < Duration::from_secs(secs), "waited for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn http() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(90))
        .build()
        .unwrap()
}

/// A request's status and answer; 0 when nothing answers.
fn call(method: &str, url: &str, token: &str, body: Option<Value>) -> (u16, Value) {
    let mut r = http().request(method.parse().unwrap(), url);
    if !token.is_empty() {
        r = r.bearer_auth(token);
    }
    if let Some(b) = body {
        r = r.json(&b);
    }
    match r.send() {
        Ok(r) => (r.status().as_u16(), r.json().unwrap_or(Value::Null)),
        Err(_) => (0, Value::Null),
    }
}

fn up(url: &str) -> Option<Value> {
    let (code, v) = call("GET", &format!("{url}/.well-known/blastfurnace"), "", None);
    (code == 200).then_some(v)
}

fn has_feature(hello: &Value, name: &str) -> bool {
    !hello["features"][name].is_null()
}

/// Registers with an invite or a setup token; answers the session.
fn register(url: &str, handle: &str, code: &str) -> (u16, Value) {
    let public = DeviceKey::generate().public().to_b64();
    call(
        "POST",
        &format!("{url}/v1/register"),
        "",
        Some(
            json!({"handle": handle, "name": handle, "password": PASSWORD, "invite": code,
                    "device": {"public": public, "name": "test"}}),
        ),
    )
}

fn token(v: &(u16, Value)) -> String {
    assert_eq!(v.0, 200, "{}", v.1);
    v.1["token"].as_str().unwrap().to_string()
}

fn code_of(link: &Value) -> String {
    link.as_str()
        .unwrap()
        .rsplit_once("/join/")
        .unwrap()
        .1
        .to_string()
}

impl Host {
    /// A new main server and its admin's session.
    fn new(args: &[&str]) -> (Host, String) {
        Host::with_env(args, |_| vec![])
    }

    /// The same, with these settings in the main server's environment.
    fn with_env(args: &[&str], env: impl FnOnce(&Path) -> Vec<(String, String)>) -> (Host, String) {
        let dir = tempfile::tempdir().unwrap();
        let port = free_port();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let env = env(dir.path());
        let child = start(dir.path(), port, &args, &env);
        let h = Host {
            url: format!("http://127.0.0.1:{port}"),
            dir,
            child,
            port,
            args,
            env,
        };
        until("the main server", 30, || up(&h.url));
        let t = std::fs::read_to_string(h.data().join("setup-token")).unwrap();
        let t = token(&register(&h.url, "boss", t.trim()));
        (h, t)
    }

    fn data(&self) -> std::path::PathBuf {
        self.dir.path().join("data")
    }

    fn again(&mut self) {
        self.child = start(self.dir.path(), self.port, &self.args, &self.env);
        until("the main server again", 30, || up(&self.url));
    }

    fn team(&self, token: &str, name: &str) -> Value {
        let (code, v) = self.admin("POST", "", token, Some(json!({ "name": name })));
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["team"]["state"], "running", "{v}");
        v
    }

    fn admin(&self, method: &str, path: &str, token: &str, b: Option<Value>) -> (u16, Value) {
        call(
            method,
            &format!("{}/v1/admin/teams{path}", self.url),
            token,
            b,
        )
    }

    fn row(&self, token: &str, id: &str) -> Value {
        let (code, v) = self.admin("GET", "", token, None);
        assert_eq!(code, 200, "{v}");
        let t = v["teams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id);
        t.cloned().unwrap_or(Value::Null)
    }

    fn wait_state(&self, token: &str, id: &str, state: &str) -> Value {
        until(&format!("{id} to be {state}"), 40, || {
            Some(self.row(token, id)).filter(|r| r["state"] == state)
        })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Teams go by themselves; the folder shouldn't go under them.
        let t = Instant::now();
        while !processes(&self.data().display().to_string()).is_empty()
            && t.elapsed() < Duration::from_secs(15)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The processes whose command line has `part`.
fn processes(part: &str) -> Vec<i32> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,args="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(part) && l.contains("blastfurnace-server"))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

fn kill(pid: i32) {
    let s = Command::new("kill").args(["-9", &pid.to_string()]).status();
    assert!(s.unwrap().success());
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_else(|| panic!("no {k} in {v}"))
}

#[test]
fn teams_are_kept_apart() {
    let (h, boss) = Host::new(&[]);
    assert!(has_feature(&up(&h.url).unwrap(), "hosting"));
    let made = h.team(&boss, "Kitchen");
    let (id, url) = (text(&made["team"], "id"), text(&made["team"], "url"));
    assert_ne!(url, h.url);
    assert_eq!(made["team"]["needs_admin"], true);

    // Its link leads to the team, not to the main server, and works once.
    let link = text(&made, "setup_link");
    assert!(link.starts_with(&format!("{url}/join/bfsetup_")), "{link}");
    let code = code_of(&made["setup_link"]);
    let page = http().get(link).send().unwrap().text().unwrap();
    assert!(page.contains("Set up Kitchen"), "{page}");
    let (c, info) = call("GET", &format!("{url}/v1/public/join/{code}"), "", None);
    assert_eq!((c, &info["kind"]), (200, &json!("setup")), "{info}");
    assert_eq!(register(&h.url, "chef", &code).0, 403);
    assert_eq!(register(url, "chef", "").0, 403, "only the link registers");
    let chef = token(&register(url, "chef", &code));
    assert_ne!(register(url, "chef2", &code).0, 200, "used up");
    until("the list to show the admin", 20, || {
        let r = h.row(&boss, id);
        (r["needs_admin"] == false && r["people"] == 1).then_some(())
    });

    // Neither team knows the other's sessions, not even the host's admin's.
    let me = |u: &str, t: &str| call("GET", &format!("{u}/v1/me"), t, None).0;
    assert_eq!((me(&h.url, &boss), me(url, &chef)), (200, 200));
    assert_eq!((me(url, &boss), me(&h.url, &chef)), (401, 401));
    // Nor admin keys.
    let new_key = |u: &str, t: &str| {
        let (c, v) = call(
            "POST",
            &format!("{u}/v1/admin/keys"),
            t,
            Some(json!({"name": "k"})),
        );
        assert_eq!(c, 200, "{v}");
        text(&v, "key").to_string()
    };
    let (host_key, team_key) = (new_key(&h.url, &boss), new_key(url, &chef));
    let health = |u: &str, t: &str| call("GET", &format!("{u}/v1/admin/health"), t, None).0;
    assert_eq!(
        (health(&h.url, &host_key), health(url, &team_key)),
        (200, 200)
    );
    assert_eq!(
        (health(url, &host_key), health(&h.url, &team_key)),
        (401, 401)
    );
    // Nor invites.
    let invite = |u: &str, t: &str| {
        let (c, v) = call("POST", &format!("{u}/v1/invites/link"), t, Some(json!({})));
        assert_eq!(c, 200, "{v}");
        code_of(&v["link"])
    };
    let theirs = invite(url, &chef);
    assert_eq!(register(&h.url, "guest", &theirs).0, 403);
    assert_eq!(register(url, "guest", &theirs).0, 200);

    // A team's admin runs that team only: the others aren't there for it.
    let hello = up(url).unwrap();
    assert!(!has_feature(&hello, "hosting"));
    for t in [&chef, &team_key] {
        let (c, _) = call("GET", &format!("{url}/v1/admin/teams"), t, None);
        assert_eq!(c, 404);
        let (c, _) = call(
            "POST",
            &format!("{url}/v1/admin/teams"),
            t,
            Some(json!({"name": "x"})),
        );
        assert_eq!(c, 404);
    }
    assert_eq!(
        call("GET", &format!("{url}/v1/public/teams"), "", None).0,
        404
    );
    // Members and strangers don't list them on the main server either.
    let guest = token(&register(&h.url, "member", &invite(&h.url, &boss)));
    assert_eq!(h.admin("GET", "", &guest, None).0, 403);
    assert_eq!(h.admin("GET", "", "", None).0, 401);

    // What reaches the machine isn't a team's to change.
    let (_, s) = call("GET", &format!("{url}/v1/admin/settings"), &chef, None);
    let keys: Vec<&str> = s["settings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| text(f, "key"))
        .collect();
    assert!(
        keys.contains(&"name") && !keys.contains(&"https_listen"),
        "{keys:?}"
    );
    let set = |v: Value| {
        call(
            "PUT",
            &format!("{url}/v1/admin/settings"),
            &chef,
            Some(json!({ "values": v })),
        )
        .0
    };
    assert_eq!(set(json!({"outbound_lan_allow": "10.0.0.0/8"})), 403);
    assert_eq!(set(json!({"public_url": "https://main.example"})), 403);
    assert_eq!(set(json!({"digest_hour": 7})), 200);
    let ai = |v: Value| call("PUT", &format!("{url}/v1/admin/ai"), &chef, Some(v)).0;
    assert_eq!(
        ai(json!({"provider": "claude-code", "model": "", "endpoint": ""})),
        403
    );
    assert_ne!(
        ai(json!({"provider": "custom", "model": "x", "endpoint": "http://10.1.2.3/v1"})),
        200
    );

    // Two teams, one name each; strangers see names and addresses only.
    let (c, v) = h.admin("POST", "", &boss, Some(json!({"name": "kitchen"})));
    assert_eq!((c, &v["code"]), (409, &json!("name_taken")));
    let (c, v) = h.admin("POST", "", &boss, Some(json!({"name": "  "})));
    assert_eq!((c, &v["code"]), (400, &json!("invalid")));
    h.team(&host_key, "Garden");
    let list = |u: &str| call("GET", &format!("{u}/v1/public/teams"), "", None).1;
    assert_eq!(
        list(&h.url)["teams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| text(t, "name"))
            .collect::<Vec<_>>(),
        ["Main", "Garden", "Kitchen"]
    );
    assert_eq!(list(&h.url)["teams"][2].as_object().unwrap().len(), 2);
    let (c, _) = h.admin(
        "PUT",
        &format!("/{id}"),
        &boss,
        Some(json!({"listed": false})),
    );
    assert_eq!(c, 200);
    assert_eq!(list(&h.url)["teams"].as_array().unwrap().len(), 2);

    // The team's process has none of the main server's environment.
    #[cfg(target_os = "linux")]
    for pid in processes(id) {
        let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
        assert!(!String::from_utf8_lossy(&env).contains("SECRET_OF_THE_HOST"));
    }
    // Folders of a team are its account's only.
    use std::os::unix::fs::PermissionsExt;
    for d in ["teams".to_string(), format!("teams/{id}")] {
        let m = std::fs::metadata(h.data().join(d)).unwrap().permissions();
        assert_eq!(m.mode() & 0o777, 0o700);
    }
    let key = |d: &Path| std::fs::read(d.join("db.key")).unwrap();
    assert_ne!(key(&h.data()), key(&h.data().join("teams").join(id)));
}

#[test]
fn teams_live_and_die_with_the_main_server() {
    let (mut h, boss) = Host::new(&[]);
    let a = h.team(&boss, "One");
    let b = h.team(&boss, "Two");
    let (a_id, a_url) = (text(&a["team"], "id"), text(&a["team"], "url"));
    let (b_id, b_url) = (text(&b["team"], "id"), text(&b["team"], "url"));
    let ann = token(&register(a_url, "ann", &code_of(&a["setup_link"])));

    // A team that dies comes back; the other doesn't notice.
    let was = processes(b_id);
    let old = processes(a_id);
    assert_eq!((old.len(), was.len()), (1, 1));
    kill(old[0]);
    until("the team to come back", 30, || {
        (up(a_url).is_some() && processes(a_id) != old).then_some(())
    });
    assert_eq!(processes(b_id), was);
    assert_eq!(call("GET", &format!("{a_url}/v1/me"), &ann, None).0, 200);

    // Pausing stops it, and it stays so.
    let act = |h: &Host, id: &str, what: &str| {
        let (c, v) = h.admin("POST", &format!("/{id}/{what}"), &boss, None);
        assert_eq!(c, 200, "{v}");
    };
    act(&h, b_id, "pause");
    assert_eq!(h.row(&boss, b_id)["state"], "paused");
    assert!(processes(b_id).is_empty() && up(b_url).is_none());

    // The main server is killed outright: its teams stop by themselves.
    let last = processes(a_id);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    until("the team to stop too", 15, || {
        processes(a_id).is_empty().then_some(())
    });
    assert_eq!(last.len(), 1);

    // Someone else has a team's port now: that team says so, and the main
    // server and its other team run.
    let port: u16 = a_url.rsplit_once(':').unwrap().1.parse().unwrap();
    let thief = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    h.again();
    let failed = h.wait_state(&boss, a_id, "failed");
    assert!(text(&failed, "reason").contains("stopped"), "{failed}");
    assert_eq!(h.row(&boss, b_id)["state"], "paused");
    act(&h, b_id, "resume");
    assert_eq!(h.row(&boss, b_id)["state"], "running");
    assert!(up(b_url).is_some());
    drop(thief);
    h.wait_state(&boss, a_id, "running");
    assert_eq!(
        call("GET", &format!("{a_url}/v1/me"), &ann, None).0,
        200,
        "same address, same sessions"
    );

    // Two still has no admin: its link works after the restarts, and a new
    // one replaces it.
    let old_link = code_of(&b["setup_link"]);
    let (c, v) = h.admin("POST", &format!("/{b_id}/setup-link"), &boss, None);
    assert_eq!(c, 200, "{v}");
    assert_eq!(register(b_url, "bob", &old_link).0, 403);
    let bob = token(&register(b_url, "bob", &code_of(&v["setup_link"])));

    // A team's admin restarts that team, and nothing else.
    let (one, two) = (processes(a_id), processes(b_id));
    let (c, v) = call(
        "POST",
        &format!("{b_url}/v1/admin/restart"),
        &bob,
        Some(json!({"confirm": true})),
    );
    assert_eq!((c, &v["by"]), (200, &json!("host")), "{v}");
    until("the team to restart", 30, || {
        (processes(b_id) != two && up(b_url).is_some()).then_some(())
    });
    assert_eq!(processes(a_id), one);

    // Stopped politely (Ctrl-C), the main server waits for its teams.
    let pid = h.child.id().to_string();
    Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(h.child.wait().unwrap().success());
    assert!(processes(a_id).is_empty() && processes(b_id).is_empty());
}

#[test]
fn removing_a_team_keeps_a_backup_that_restores() {
    let (h, boss) = Host::new(&[]);
    let made = h.team(&boss, "Old project");
    let (id, url) = (text(&made["team"], "id"), text(&made["team"], "url"));
    token(&register(url, "ann", &code_of(&made["setup_link"])));
    let row = until("the first admin to show", 20, || {
        Some(h.row(&boss, id)).filter(|r| r["needs_admin"] == false)
    });
    assert!(
        row["can"].as_array().unwrap().contains(&json!("remove")),
        "{row}"
    );

    // A backup while it runs.
    let (c, v) = h.admin("POST", &format!("/{id}/backup"), &boss, None);
    assert_eq!(c, 200, "{v}");
    let row = until("the backup", 60, || {
        Some(h.row(&boss, id))
            .filter(|r| r["backup"]["running"] == false && !r["backup"]["at"].is_null())
    });
    assert_eq!(
        (&row["backup"]["ok"], &row["backup"]["checked"]),
        (&json!(true), &json!(true)),
        "{row}"
    );

    // An admin key can't remove it, nor someone who typed another name.
    let (_, k) = call(
        "POST",
        &format!("{}/v1/admin/keys", h.url),
        &boss,
        Some(json!({"name": "k"})),
    );
    let sure = Some(json!({"confirm": "Old project"}));
    let gone = format!("/{id}/remove");
    assert_ne!(h.admin("POST", &gone, text(&k, "key"), sure.clone()).0, 200);
    let (c, v) = h.admin("POST", &gone, &boss, Some(json!({"confirm": "old"})));
    assert_eq!((c, &v["code"]), (409, &json!("confirm_needed")));
    assert!(up(url).is_some());

    // If the backup can't be written, the team stays and runs.
    let backups = h.data().join("team-backups");
    std::fs::rename(&backups, h.data().join("kept")).unwrap();
    std::fs::write(&backups, "in the way").unwrap();
    let (c, v) = h.admin("POST", &gone, &boss, sure.clone());
    assert_eq!((c, &v["code"]), (409, &json!("backup_failed")), "{v}");
    let row = h.wait_state(&boss, id, "running");
    assert_eq!(row["backup"]["ok"], false, "{row}");
    std::fs::remove_file(&backups).unwrap();

    let (c, v) = h.admin("POST", &gone, &boss, sure);
    assert_eq!(c, 200, "{v}");
    assert_eq!(h.row(&boss, id), Value::Null);
    assert!(up(url).is_none() && processes(id).is_empty());
    assert!(!h.data().join("teams").join(id).exists());
    assert!(Path::new(text(&v, "folder"))
        .join("blastfurnace.db")
        .exists());

    // The backup makes a server of its own, with the team in it.
    let new = h.dir.path().join("restored");
    let key = h.data().join("team-backup-keys").join(format!("{id}.key"));
    let run = |args: &[&str]| {
        let o = Command::new(PROGRAM)
            .arg("--data")
            .arg(&new)
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    run(&[
        "backup",
        "restore",
        text(&v, "backup"),
        "--key",
        &format!("file:{}", key.display()),
    ]);
    assert!(run(&["user", "list"]).contains("@ann"));
    let (_, a) = call("GET", &format!("{}/v1/admin/audit", h.url), &boss, None);
    let a = a.to_string();
    assert!(a.contains("team_made") && a.contains("team_removed"), "{a}");
}

#[test]
fn names_share_one_https_port() {
    let certs = tempfile::tempdir().unwrap();
    let at = |n: &str| certs.path().join(n).display().to_string();
    let made = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "2",
        ])
        .args([
            "-subj",
            "/CN=main.example.com",
            "-addext",
            "subjectAltName=DNS:main.example.com,DNS:shop.example.com",
        ])
        .args([
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
            &at("key.pem"),
            "-out",
            &at("cert.pem"),
        ])
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let https = free_port();
    let (h, boss) = Host::new(&[
        "--https-listen",
        &format!("127.0.0.1:{https}"),
        "--tls-cert",
        &at("cert.pem"),
        "--tls-key",
        &at("key.pem"),
        "--public-url",
        &format!("https://main.example.com:{https}"),
    ]);
    let address = format!("https://shop.example.com:{https}");
    let (c, v) = h.admin(
        "POST",
        "",
        &boss,
        Some(json!({"name": "Shop", "address": address})),
    );
    assert_eq!(c, 200, "{v}");
    let id = text(&v["team"], "id");
    assert_eq!(v["team"]["url"], address, "{v}");
    assert_eq!(v["team"]["forward_to"], Value::Null);
    let (c, x) = h.admin(
        "POST",
        "",
        &boss,
        Some(json!({"name": "Shop 2", "address": address})),
    );
    assert_eq!((c, &x["code"]), (409, &json!("address_taken")));

    let root = reqwest::Certificate::from_pem(&std::fs::read(at("cert.pem")).unwrap()).unwrap();
    let to: std::net::SocketAddr = ([127, 0, 0, 1], https).into();
    let client = |http1: bool| {
        let b = reqwest::blocking::Client::builder().no_proxy();
        let b = if http1 { b.http1_only() } else { b };
        b.tls_certs_only([root.clone()])
            .resolve("main.example.com", to)
            .resolve("shop.example.com", to)
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap()
    };
    let name = |host: &str| {
        let r = client(false)
            .get(format!("https://{host}:{https}/.well-known/blastfurnace"))
            .send()
            .map_err(|e| format!("{e:?}"))?;
        let v: Value = r.json().map_err(|e| e.to_string())?;
        Ok::<_, String>(v["server"].clone())
    };
    until("the https port", 20, || name("main.example.com").ok());
    assert_eq!(name("main.example.com"), Ok(json!("Main")));
    assert_eq!(name("shop.example.com"), Ok(json!("Shop")));

    // One connection can't be used for the other team's name.
    for (url, host) in [("main", "shop"), ("shop", "main")] {
        let r = client(true)
            .get(format!(
                "https://{url}.example.com:{https}/.well-known/blastfurnace"
            ))
            .header("host", format!("{host}.example.com:{https}"))
            .send();
        if let Ok(r) = r {
            assert_eq!(r.status().as_u16(), 421, "{url} asked for {host}");
        } else {
            panic!("{r:?}");
        }
    }
    // While the team is paused its name leads nowhere, not to the main team.
    let (c, _) = h.admin("POST", &format!("/{id}/pause"), &boss, None);
    assert_eq!(c, 200);
    assert!(name("shop.example.com").is_err());
    assert_eq!(name("main.example.com"), Ok(json!("Main")));
}

/// A team that hides itself (`server.hidden`) goes from the list people
/// choose from, on its own admin's word; the others stay.
#[test]
fn a_hidden_team_isnt_named() {
    let (h, boss) = Host::new(&[]);
    let made = h.team(&boss, "Kitchen");
    let (id, url) = (text(&made["team"], "id"), text(&made["team"], "url"));
    let chef = token(&register(url, "chef", &code_of(&made["setup_link"])));
    let (c, v) = h.admin(
        "PUT",
        &format!("/{id}"),
        &boss,
        Some(json!({"listed": true})),
    );
    assert_eq!(c, 200, "{v}");
    let named = || -> Vec<String> {
        let v = call("GET", &format!("{}/v1/public/teams", h.url), "", None).1;
        let t = v["teams"].as_array().unwrap();
        t.iter().map(|t| text(t, "name").to_string()).collect()
    };
    let hide = |u: &str, t: &str, on: bool| {
        let (c, v) = call(
            "PUT",
            &format!("{u}/v1/admin/settings"),
            t,
            Some(json!({"values": {"hidden": on}})),
        );
        assert_eq!(c, 200, "{v}");
    };
    assert_eq!(named(), ["Main", "Kitchen"]);
    hide(url, &chef, true);
    until("the team to go", 5, || (named() == ["Main"]).then_some(()));
    assert_eq!(h.row(&boss, id)["hidden"], true);
    // It is there as before for whoever has its address.
    assert!(up(url).is_some());
    // The first team hides on its own, and the other shows itself again.
    hide(&h.url, &boss, true);
    hide(url, &chef, false);
    until("only the team", 5, || {
        (named() == ["Kitchen"]).then_some(())
    });
}

#[test]
fn a_hidden_admin_stays_hidden_with_several_teams() {
    let (mut h, boss) = Host::new(&[]);
    let made = h.team(&boss, "Kitchen");
    let (id, url) = (
        text(&made["team"], "id").to_string(),
        text(&made["team"], "url").to_string(),
    );
    let chef = token(&register(&url, "rikkado", &code_of(&made["setup_link"])));
    let link = |u: &str, t: &str| {
        let (c, v) = call("POST", &format!("{u}/v1/invites/link"), t, Some(json!({})));
        assert_eq!(c, 200, "{v}");
        code_of(&v["link"])
    };
    let sent_before = link(&url, &chef);
    let ken = token(&register(&url, "ken", &link(&url, &chef)));
    let hide = |u: &str, t: &str| {
        let r = call(
            "PUT",
            &format!("{u}/v1/account/hidden"),
            t,
            Some(json!({"hidden": true})),
        );
        assert_eq!((r.0, &r.1["hidden"]), (200, &json!(true)), "{}", r.1);
        assert_eq!(r.1["shown_as"]["handle"], "server-admin");
    };
    let unlisted = |u: &str, t: &str| {
        call("GET", &format!("{u}/v1/account/hidden"), t, None).1["unlisted_admins"].clone()
    };
    hide(&url, &chef);

    // Hiding is that team's own: the first team knows nothing of it, and
    // the name is free there, for someone who isn't hidden.
    assert_eq!(
        (unlisted(&url, &ken), unlisted(&h.url, &boss)),
        (json!(1), json!(0))
    );
    let other = token(&register(&h.url, "rikkado", &link(&h.url, &boss)));
    assert_eq!(unlisted(&h.url, &other), 0);
    // The first team's admin hides too, with the same stand-in.
    hide(&h.url, &boss);
    assert_eq!(
        (unlisted(&url, &ken), unlisted(&h.url, &other)),
        (json!(1), json!(1))
    );

    let page = |u: String| {
        let r = http().get(&u).send().unwrap();
        assert!(r.status().is_success(), "{u}: {}", r.status());
        r.text().unwrap()
    };
    let check = |h: &Host, url: &str, ken: &str, chef: &str| {
        // An invite's page and answer, for one sent before and one after.
        for code in [sent_before.clone(), link(url, chef)] {
            let (c, v) = call("GET", &format!("{url}/v1/public/join/{code}"), "", None);
            assert_eq!(
                (c, &v["from"]["name"]),
                (200, &json!("Server admin")),
                "{v}"
            );
            assert!(!v.to_string().contains("rikkado"), "{v}");
            let p = page(format!("{url}/join/{code}"));
            assert!(p.contains("Server admin") && !p.contains("rikkado"), "{p}");
        }
        // What strangers read before they sign in to the team.
        let hello = page(format!("{url}/.well-known/blastfurnace"));
        assert!(!hello.contains("rikkado"), "{hello}");
        // The team list, for strangers and for the host's admin, who isn't
        // an admin of that team.
        let (c, v) = call("GET", &format!("{}/v1/public/teams", h.url), "", None);
        assert_eq!((c, v["teams"].as_array().unwrap().len()), (200, 2), "{v}");
        assert!(!v.to_string().contains("rikkado"), "{v}");
        let (c, v) = h.admin("GET", "", &boss, None);
        assert_eq!(c, 200, "{v}");
        assert!(!v.to_string().contains("rikkado"), "{v}");
        // The team's own members.
        let (c, v) = call("GET", &format!("{url}/v1/directory"), ken, None);
        assert_eq!(c, 200, "{v}");
        assert!(v.to_string().contains("Server admin"), "{v}");
        assert!(!v.to_string().contains("rikkado"), "{v}");
    };
    check(&h, &url, &ken, &chef);
    // The team has its admin, so nobody is offered a link to become one.
    let row = until("the team's report", 40, || {
        Some(h.row(&boss, &id)).filter(|r| r["people"] == 2)
    });
    assert_eq!(row["needs_admin"], false);
    let (c, _) = h.admin("POST", &format!("/{id}/setup-link"), &boss, None);
    assert_ne!(c, 200);

    // All of it holds after both servers start again, and the admin still
    // signs in to the team with their own handle.
    let _ = h.child.kill();
    let _ = h.child.wait();
    until("the team to stop", 30, || {
        processes(&h.data().display().to_string())
            .is_empty()
            .then_some(())
    });
    h.again();
    h.wait_state(&boss, &id, "running");
    check(&h, &url, &ken, &chef);
    let sign_in = |handle: &str| {
        let public = DeviceKey::generate().public().to_b64();
        call(
            "POST",
            &format!("{url}/v1/login"),
            "",
            Some(json!({"handle": handle, "password": PASSWORD,
                        "device": {"public": public, "name": "again"}})),
        )
        .0
    };
    assert_eq!(sign_in("rikkado"), 200);
    assert_ne!(sign_in("server-admin"), 200);
}

/// The first team is the server itself, so its backup key can't be kept in
/// its own data folder, and keeping it next to the backups would hand both
/// to whoever copies that folder. With only a backup folder set, Back up
/// isn't offered and says what's missing, rather than failing every time.
#[test]
fn the_first_team_backs_up_only_with_a_key_place() {
    let (h, boss) = Host::with_env(&[], |dir| {
        let to = dir.join("backups");
        std::fs::create_dir(&to).unwrap();
        vec![("BLASTFURNACE_BACKUP_DIR".into(), to.display().to_string())]
    });
    let row = h.row(&boss, "main");
    assert_eq!(row["can"], json!([]), "{row}");
    let (c, v) = h.admin("POST", "/main/backup", &boss, None);
    assert_eq!(c, 400, "{v}");
    assert!(
        v.to_string().contains("BLASTFURNACE_BACKUP_KEY_PLACE"),
        "{v}"
    );
    // Nothing was tried, so the server's health has nothing to say.
    assert!(h.row(&boss, "main")["backup"]["at"].is_null(), "{row}");
}
