// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A stand-in for Boat's API, and for a small Gitea repository, on this
//! machine (debug builds only), to try sandboxes without a Boat account or
//! a forge: `cargo run -p blastfurnace-server --example boat_standin`.
//!
//! **It isolates nothing.** Each "sandbox" is a folder under the system's
//! temporary folder, and its commands run there as you, with `HOME` set to
//! that folder. A fake `claude` (and `codex`) on its `PATH` plays the
//! agent. Only this server's own commands reach it; it listens on
//! 127.0.0.1 only.
//!
//! The knobs in [`Knobs`] make it misbehave, for tests: a create that
//! seems to fail but made the sandbox, deletions that fail, a push the
//! forge refuses.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// The key the stand-in takes. Obviously not a real one.
pub const KEY: &str = "boat_standin_not_a_real_key";
/// Its forge token, as fake.
pub const FORGE_TOKEN: &str = "standin-forge-token-not-real";
pub const REPO: &str = "team/app";

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// What the fake agent does unless a test says otherwise: reads the
/// prompt, changes a file, and answers.
pub const AGENT: &str = r#"cat > /dev/null
printf 'hello from the sandbox\n' > NOTES.md
echo "Done: I added NOTES.md."
"#;

#[derive(Debug, Clone)]
pub struct Knobs {
    /// The next creates make the sandbox but answer 502.
    pub create_unsure: u32,
    /// The next deletions fail.
    pub fail_deletes: u32,
    /// The forge refuses pushes.
    pub fail_push: bool,
    /// The plan has network controls (inbound `boat-only`).
    pub inbound: bool,
    /// The fake agent's script.
    pub agent: String,
    /// What `usage` says a sandbox cost, in place of its time.
    pub dollars: Option<f64>,
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            create_unsure: 0,
            fail_deletes: 0,
            fail_push: false,
            inbound: true,
            agent: AGENT.into(),
            dollars: None,
        }
    }
}

#[derive(Default)]
struct Machine {
    dir: PathBuf,
    labels: BTreeMap<String, String>,
    body: Value,
    deleted: bool,
    created: i64,
    ended: Option<i64>,
    rate: f64,
    procs: HashMap<i64, Child>,
}

pub struct Fake {
    root: PathBuf,
    pub knobs: Mutex<Knobs>,
    machines: Mutex<BTreeMap<String, Machine>>,
    idem: Mutex<HashMap<String, String>>,
    /// What was pushed: (branch, request body).
    pub pushes: Mutex<Vec<(String, Value)>>,
    /// Every create request's body, as sent.
    pub creates: Mutex<Vec<Value>>,
    next: Mutex<u64>,
}

impl Fake {
    pub fn new() -> Arc<Self> {
        let root = std::env::temp_dir().join(format!(
            "blastfurnace-boat-standin-{}",
            blastfurnace_proto::new_id("x")
        ));
        let _ = std::fs::create_dir_all(&root);
        Arc::new(Self {
            root,
            knobs: Mutex::new(Knobs::default()),
            machines: Default::default(),
            idem: Default::default(),
            pushes: Default::default(),
            creates: Default::default(),
            next: Default::default(),
        })
    }

    pub fn knobs(&self) -> std::sync::MutexGuard<'_, Knobs> {
        self.knobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sandboxes still there (not deleted).
    pub fn live(&self) -> Vec<String> {
        self.machines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, m)| !m.deleted)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// A sandbox's folder, to look in.
    pub fn dir_of(&self, id: &str) -> Option<PathBuf> {
        self.machines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|m| m.dir.clone())
    }

    /// Makes one as if someone else (or a crash) had: for reconcile tests.
    pub fn plant(&self, labels: BTreeMap<String, String>) -> String {
        let id = self.make_id();
        let dir = self.root.join(&id);
        let _ = std::fs::create_dir_all(&dir);
        self.machines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                Machine {
                    dir,
                    labels,
                    created: blastfurnace_proto::now_ms(),
                    rate: 0.036,
                    ..Default::default()
                },
            );
        id
    }

    fn make_id(&self) -> String {
        const A: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
        let mut n = self.next.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        let mut x = *n + 1000 * (std::process::id() as u64 % 1000);
        let mut s = String::new();
        for _ in 0..8 {
            s.push(A[(x % A.len() as u64) as usize] as char);
            x /= A.len() as u64;
        }
        format!("bx_{s}")
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        for m in self
            .machines
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            for c in m.procs.values_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

type S = State<Arc<Fake>>;

fn err(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"ok": false, "type": "sandbox.error", "status": status.as_u16(), "code": code,
                    "message": message, "error": {"code": code, "message": message}, "requestId": "req_standin"})),
    )
        .into_response()
}

fn authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {KEY}"))
}

macro_rules! auth {
    ($h:expr) => {
        if !authed(&$h) {
            return err(StatusCode::UNAUTHORIZED, "unauthorized", "bad key");
        }
    };
}

fn price(kind: &str) -> f64 {
    match kind {
        "small" => 0.018,
        "large" => 0.072,
        "xlarge" => 0.2,
        _ => 0.036,
    }
}

async fn limits(State(f): S, h: HeaderMap) -> Response {
    auth!(h);
    let inbound = f.knobs().inbound;
    Json(json!({"ok": true, "type": "limits.info", "canStart": true,
                "features": [{"key": "networkControls", "available": inbound}]}))
    .into_response()
}

async fn create(State(f): S, h: HeaderMap, Json(b): Json<Value>) -> Response {
    auth!(h);
    f.creates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(b.clone());
    if b["network"]["inbound"].is_string() && !f.knobs().inbound {
        return err(
            StatusCode::FORBIDDEN,
            "plan_required",
            "network controls need a larger plan",
        );
    }
    let key = h
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if let Some(k) = &key {
        if let Some(id) = f
            .idem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(k)
            .cloned()
        {
            return (
                StatusCode::ACCEPTED,
                Json(json!({"ok": true, "sandbox": {"id": id, "state": "provisioning"}})),
            )
                .into_response();
        }
    }
    let id = f.make_id();
    let dir = f.root.join(&id);
    let _ = std::fs::create_dir_all(dir.join("bin"));
    let agent = f.knobs().agent.clone();
    for name in ["claude", "codex"] {
        let p = dir.join("bin").join(name);
        let _ = std::fs::write(&p, format!("#!/bin/sh\n{agent}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755));
        }
    }
    let labels: BTreeMap<String, String> =
        serde_json::from_value(b["labels"].clone()).unwrap_or_default();
    let kind = b["type"].as_str().unwrap_or("default").to_string();
    f.machines.lock().unwrap_or_else(|e| e.into_inner()).insert(
        id.clone(),
        Machine {
            dir,
            labels,
            body: b,
            created: blastfurnace_proto::now_ms(),
            rate: price(&kind),
            ..Default::default()
        },
    );
    if let Some(k) = key {
        f.idem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(k, id.clone());
    }
    {
        let mut k = f.knobs();
        if k.create_unsure > 0 {
            k.create_unsure -= 1;
            return err(StatusCode::BAD_GATEWAY, "upstream", "the answer was lost");
        }
    }
    (
        StatusCode::ACCEPTED,
        Json(json!({"ok": true, "type": "sandbox.created", "sandbox": {"id": id, "state": "provisioning"}, "ttlSeconds": 3600})),
    )
        .into_response()
}

async fn list(State(f): S, h: HeaderMap, Query(q): Query<Vec<(String, String)>>) -> Response {
    auth!(h);
    let want: Vec<(String, String)> = q
        .iter()
        .filter(|(k, _)| k == "label")
        .filter_map(|(_, v)| {
            v.split_once('=')
                .map(|(a, b)| (a.to_string(), b.to_string()))
        })
        .collect();
    let out: Vec<Value> = f
        .machines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(_, m)| !m.deleted)
        .filter(|(_, m)| want.iter().all(|(k, v)| m.labels.get(k) == Some(v)))
        .map(|(id, m)| json!({"id": id, "state": "ready", "labels": m.labels}))
        .collect();
    Json(json!({"ok": true, "type": "sandbox.list", "sandboxes": out, "pageInfo": {"hasMore": false, "nextCursor": null}}))
        .into_response()
}

async fn one(State(f): S, h: HeaderMap, Path(id): Path<String>) -> Response {
    auth!(h);
    match f
        .machines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
    {
        Some(m) if !m.deleted => {
            Json(json!({"ok": true, "sandbox": {"id": id, "state": "ready", "labels": m.labels}}))
                .into_response()
        }
        _ => err(StatusCode::NOT_FOUND, "not_found", "no such sandbox"),
    }
}

async fn patch(
    State(f): S,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> Response {
    auth!(h);
    match f
        .machines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(&id)
    {
        Some(m) if !m.deleted => {
            m.body["ttlSeconds"] = b["ttlSeconds"].clone();
            Json(json!({"ok": true})).into_response()
        }
        _ => err(StatusCode::NOT_FOUND, "not_found", "no such sandbox"),
    }
}

fn dir(f: &Fake, id: &str) -> Option<PathBuf> {
    match f.machines.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        Some(m) if !m.deleted => Some(m.dir.clone()),
        _ => None,
    }
}

fn shell(dir: &PathBuf, b: &Value) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg("-c")
        .arg(b["command"].as_str().unwrap_or(""))
        .current_dir(dir)
        .env("HOME", dir)
        .env(
            "PATH",
            format!(
                "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                dir.join("bin").display()
            ),
        );
    for (k, v) in b["env"].as_object().into_iter().flatten() {
        c.env(k, v.as_str().unwrap_or(""));
    }
    c
}

async fn command(
    State(f): S,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> Response {
    auth!(h);
    let Some(d) = dir(&f, &id) else {
        return err(StatusCode::NOT_FOUND, "not_found", "no such sandbox");
    };
    let mut c = shell(&d, &b);
    if b["detached"] == true {
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = match c.spawn() {
            Ok(x) => x,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, "spawn", &e.to_string()),
        };
        let pid = child.id() as i64;
        if let Some(m) = f
            .machines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&id)
        {
            m.procs.insert(pid, child);
        }
        return Json(json!({"ok": true, "type": "command.started", "processId": pid, "pid": pid}))
            .into_response();
    }
    let stdin = b["stdin"].as_str().unwrap_or("").to_string();
    let out = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut ch = c.spawn()?;
        if let Some(mut i) = ch.stdin.take() {
            let _ = i.write_all(stdin.as_bytes());
        }
        ch.wait_with_output()
    })
    .await;
    match out {
        Ok(Ok(o)) => Json(
            json!({"ok": true, "type": "command.finished", "success": o.status.success(),
            "exitCode": o.status.code(), "stdout": String::from_utf8_lossy(&o.stdout),
            "stderr": String::from_utf8_lossy(&o.stderr), "timedOut": false}),
        )
        .into_response(),
        _ => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "spawn",
            "couldn't run it",
        ),
    }
}

async fn command_status(
    State(f): S,
    h: HeaderMap,
    Path((id, pid)): Path<(String, i64)>,
) -> Response {
    auth!(h);
    let mut ms = f.machines.lock().unwrap_or_else(|e| e.into_inner());
    let Some(c) = ms.get_mut(&id).and_then(|m| m.procs.get_mut(&pid)) else {
        return err(StatusCode::NOT_FOUND, "not_found", "no such process");
    };
    match c.try_wait() {
        Ok(None) => Json(json!({"ok": true, "status": "running", "running": true, "exitCode": null})).into_response(),
        Ok(Some(s)) => Json(json!({"ok": true, "status": "exited", "running": false, "exitCode": s.code().unwrap_or(-1)}))
            .into_response(),
        Err(_) => Json(json!({"ok": true, "status": "lost", "running": false, "exitCode": null})).into_response(),
    }
}

async fn command_kill(State(f): S, h: HeaderMap, Path((id, pid)): Path<(String, i64)>) -> Response {
    auth!(h);
    if let Some(c) = f
        .machines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(&id)
        .and_then(|m| m.procs.get_mut(&pid))
    {
        let _ = c.kill();
        let _ = c.wait();
    }
    Json(json!({"ok": true})).into_response()
}

fn local_path(d: &std::path::Path, path: &str) -> Option<PathBuf> {
    let rest = path.strip_prefix("/home/user/")?;
    if rest.split('/').any(|x| x == ".." || x.is_empty()) {
        return None;
    }
    Some(d.join(rest))
}

async fn put_file(
    State(f): S,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> Response {
    auth!(h);
    let Some(d) = dir(&f, &id) else {
        return err(StatusCode::NOT_FOUND, "not_found", "no such sandbox");
    };
    let Some(p) = local_path(&d, b["path"].as_str().unwrap_or("")) else {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            "files go under /home/user",
        );
    };
    let bytes = match b["encoding"].as_str() {
        Some("base64") => match B64.decode(b["content"].as_str().unwrap_or("")) {
            Ok(x) => x,
            Err(_) => return err(StatusCode::BAD_REQUEST, "invalid_content", "bad base64"),
        },
        _ => b["content"].as_str().unwrap_or("").as_bytes().to_vec(),
    };
    if bytes.len() > 5 * 1024 * 1024 {
        return err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "5 MiB at most",
        );
    }
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&p, bytes) {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, "write", &e.to_string()),
    }
}

async fn get_file(
    State(f): S,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    auth!(h);
    let Some(d) = dir(&f, &id) else {
        return err(StatusCode::NOT_FOUND, "not_found", "no such sandbox");
    };
    let Some(p) = local_path(&d, q.get("path").map(String::as_str).unwrap_or("")) else {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            "files are under /home/user",
        );
    };
    match std::fs::read(&p) {
        Ok(b) if b.len() > 5 * 1024 * 1024 => err(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large", "5 MiB at most"),
        Ok(b) => Json(json!({"ok": true, "type": "file.read", "encoding": "base64", "size": b.len(), "content": B64.encode(b)}))
            .into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "not_found", "no such file"),
    }
}

async fn delete(State(f): S, h: HeaderMap, Path(id): Path<String>) -> Response {
    auth!(h);
    if h.get("x-ascii-confirm-delete")
        .and_then(|v| v.to_str().ok())
        != Some(id.as_str())
    {
        return err(
            StatusCode::BAD_REQUEST,
            "confirmation_required",
            "say the id again",
        );
    }
    {
        let mut k = f.knobs();
        if k.fail_deletes > 0 {
            k.fail_deletes -= 1;
            return err(StatusCode::SERVICE_UNAVAILABLE, "busy", "try again");
        }
    }
    let mut ms = f.machines.lock().unwrap_or_else(|e| e.into_inner());
    match ms.get_mut(&id) {
        Some(m) if !m.deleted => {
            for c in m.procs.values_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
            m.deleted = true;
            m.ended = Some(blastfurnace_proto::now_ms());
            let _ = std::fs::remove_dir_all(&m.dir);
            (StatusCode::ACCEPTED, Json(json!({"ok": true, "operation": {"id": format!("bdop_{}", &id[3..]), "status": "pending"}})))
                .into_response()
        }
        _ => err(StatusCode::NOT_FOUND, "not_found", "no such sandbox"),
    }
}

async fn deletion(State(_f): S, h: HeaderMap, Path(op): Path<String>) -> Response {
    auth!(h);
    Json(json!({"ok": true, "operation": {"id": op, "status": "completed"}})).into_response()
}

async fn usage(State(f): S, h: HeaderMap, Path(id): Path<String>) -> Response {
    auth!(h);
    let dollars = f.knobs().dollars;
    match f
        .machines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
    {
        Some(m) => {
            let end = m.ended.unwrap_or_else(blastfurnace_proto::now_ms);
            let secs = (end - m.created).max(0) / 1000;
            Json(json!({"ok": true, "seconds": secs, "running": !m.deleted,
                        "dollars": dollars.unwrap_or(secs as f64 * m.rate / 3600.0)}))
            .into_response()
        }
        None => err(StatusCode::NOT_FOUND, "not_found", "no such sandbox"),
    }
}

// MARK: A Gitea repository

/// The commit the stand-in's repository is at.
pub const BASE: &str = "0123456789abcdef0123456789abcdef01234567";

async fn repo(h: HeaderMap) -> Response {
    if !forge_authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"full_name": REPO, "default_branch": "main"})).into_response()
}

fn forge_authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("token {FORGE_TOKEN}"))
}

async fn branch(h: HeaderMap, Path(_b): Path<String>) -> Response {
    if !forge_authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"name": "main", "commit": {"id": BASE}})).into_response()
}

async fn archive(State(f): S, h: HeaderMap) -> Response {
    if !forge_authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let root = f.root.join("repo");
    let _ = std::fs::create_dir_all(root.join("app"));
    let _ = std::fs::write(root.join("app/README.md"), "# App\n");
    let _ = std::fs::write(root.join("app/main.txt"), "one\n");
    let out = Command::new("tar")
        .args(["-czf", "-", "-C"])
        .arg(&root)
        .arg("app")
        .output();
    match out {
        Ok(o) if o.status.success() => (StatusCode::OK, Bytes::from(o.stdout)).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn contents(State(f): S, h: HeaderMap, Json(b): Json<Value>) -> Response {
    if !forge_authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if f.knobs().fail_push {
        return (
            StatusCode::CONFLICT,
            Json(json!({"message": "the branch is protected"})),
        )
            .into_response();
    }
    let branch = b["new_branch"].as_str().unwrap_or("").to_string();
    f.pushes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((branch, b));
    (StatusCode::CREATED, Json(json!({"commit": {"sha": BASE}}))).into_response()
}

pub fn app(f: Arc<Fake>) -> Router {
    Router::new()
        .route("/api/v1/limits", get(limits))
        .route("/api/v1/sandboxes", get(list).post(create))
        .route(
            "/api/v1/sandboxes/{id}",
            get(one).patch(patch).delete(delete),
        )
        .route("/api/v1/sandboxes/{id}/commands", post(command))
        .route(
            "/api/v1/sandboxes/{id}/commands/{pid}",
            get(command_status).delete(command_kill),
        )
        .route("/api/v1/sandboxes/{id}/files", get(get_file).put(put_file))
        .route("/api/v1/sandboxes/{id}/usage", get(usage))
        .route("/api/v1/deletion-operations/{op}", get(deletion))
        .route("/api/v1/repos/team/app", get(repo))
        .route("/api/v1/repos/team/app/branches/{b}", get(branch))
        .route("/api/v1/repos/team/app/archive/{file}", get(archive))
        .route("/api/v1/repos/team/app/contents", post(contents))
        .with_state(f)
}

/// Serves the stand-in; answers its Boat base address.
pub async fn start() -> anyhow::Result<(String, Arc<Fake>)> {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = l.local_addr()?.port();
    let f = Fake::new();
    let app = app(f.clone());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    Ok((format!("http://127.0.0.1:{port}/api/v1"), f))
}

/// Serves it on a listener of your own, until the process ends.
pub async fn serve(l: tokio::net::TcpListener) -> anyhow::Result<()> {
    axum::serve(l, app(Fake::new())).await?;
    Ok(())
}
