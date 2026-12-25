// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Terminals (feature `terminals`): a shell on one of your own machines,
//! drawn by an app anywhere.
//!
//! The app side is a handful of actions over the server's relay
//! (`terminal_open`, `terminal_read`, `terminal_write`, …). The machine side
//! is [`serve`], which `blastfurnace worker terminals=on` runs beside its
//! work: it asks the server what to do, starts each shell in a
//! pseudo-terminal as the worker's own account, and passes bytes both ways.
//!
//! The first terminal from each of the owner's devices must be allowed at
//! the machine: the worker prints a code, the app shows the same code, and
//! `blastfurnace terminal_allow code=…` on the machine lets that device in
//! (kept in `terminals.json` in the Blastfurnace folder;
//! `terminal_revoke device=…` takes it back). A terminal is not a sandbox:
//! it can do what the worker's account can. One opened for a run starts in
//! that run's working copy.

use crate::{Client, Session};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

const T: Duration = Duration::from_secs(30);
const FILE: &str = "terminals.json";
/// How long a code shown for approval works.
const CODE_TTL: i64 = 10 * 60_000;

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|x| !x.is_empty())
        .with_context(|| format!("invalid: {k} is required"))
}

fn enc(x: &str) -> String {
    x.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

/// The app's actions.
pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        // The command line reads `code=123456` as a number.
        "terminal_allow" => {
            return match &r["code"] {
                Value::Number(n) => allow(c, &n.to_string()),
                _ => allow(c, s(r, "code")?),
            }
        }
        "terminal_revoke" => return revoke(c, s(r, "device")?),
        "terminal_devices" => return Ok(json!(load(c)?["allowed"])),
        _ => {}
    }
    let sess = c.require_session()?;
    match action {
        "terminals" => match r["node"].as_str() {
            Some(n) => c.get(&sess, &format!("/v1/terminals?node={}", enc(n)), T),
            None => c.get(&sess, "/v1/terminals", T),
        },
        "terminal_open" => {
            let node = s(r, "node")?;
            c.post(
                &sess,
                "/v1/terminals",
                &json!({"node": node, "run": r["run"], "cols": r["cols"], "rows": r["rows"]}),
            )
        }
        "terminal_read" => {
            let after = r["after"].as_u64().unwrap_or(0);
            let wait = r["wait"].as_u64().unwrap_or(15).min(20);
            c.get(
                &sess,
                &format!(
                    "/v1/terminals/{}/output?after={after}&wait={wait}",
                    enc(s(r, "terminal")?)
                ),
                Duration::from_secs(wait + 15),
            )
        }
        "terminal_write" => {
            // Base64 from apps; `text` for people at a command line.
            let data = match (r["data"].as_str(), r["text"].as_str()) {
                (Some(d), _) => d.to_string(),
                (None, Some(t)) => b64().encode(t.as_bytes()),
                _ => bail!("invalid: data (base64) or text is required"),
            };
            c.post(
                &sess,
                &format!("/v1/terminals/{}/input", enc(s(r, "terminal")?)),
                &json!({"data": data}),
            )
        }
        "terminal_resize" => c.post(
            &sess,
            &format!("/v1/terminals/{}/resize", enc(s(r, "terminal")?)),
            &json!({"cols": r["cols"], "rows": r["rows"]}),
        ),
        "terminal_close" => c.delete(&sess, &format!("/v1/terminals/{}", enc(s(r, "terminal")?))),
        a => bail!("unknown action {a}"),
    }
}

// MARK: devices allowed here

fn path(c: &Client) -> PathBuf {
    c.dir().join(FILE)
}

fn load(c: &Client) -> Result<Value> {
    let v: Value = match std::fs::read_to_string(path(c)) {
        Ok(t) => {
            serde_json::from_str(&t).with_context(|| format!("{} isn't JSON", path(c).display()))?
        }
        Err(_) => json!({}),
    };
    Ok(
        json!({"allowed": v["allowed"].as_array().cloned().unwrap_or_default(),
              "pending": v["pending"].as_array().cloned().unwrap_or_default()}),
    )
}

fn save(c: &Client, v: &Value) -> Result<()> {
    let p = path(c);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(tmp, p)?;
    Ok(())
}

fn allowed(c: &Client, device: &str) -> Result<bool> {
    Ok(load(c)?["allowed"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|a| a["device"] == device))
}

/// A code for a device asking for the first time, kept as pending.
fn ask(c: &Client, device: &str, name: &str) -> Result<String> {
    use rand::Rng;
    let code = format!("{:08}", rand::rngs::OsRng.gen_range(0..100_000_000u32));
    let now = blastfurnace_proto::now_ms();
    let mut v = load(c)?;
    let mut pending: Vec<Value> = v["pending"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p["at"].as_i64().unwrap_or(0) + CODE_TTL > now && p["device"] != device)
        .collect();
    pending.push(json!({"code": code, "device": device, "name": name, "at": now}));
    pending.truncate(20);
    v["pending"] = json!(pending);
    save(c, &v)?;
    Ok(code)
}

/// `terminal_allow {code}`, on the machine: lets the device that was shown
/// this code open terminals here.
fn allow(c: &Client, code: &str) -> Result<Value> {
    let code: String = code.chars().filter(char::is_ascii_digit).collect();
    let now = blastfurnace_proto::now_ms();
    let mut v = load(c)?;
    let pending = v["pending"].as_array().cloned().unwrap_or_default();
    let hit = pending
        .iter()
        .find(|p| p["code"] == code.as_str() && p["at"].as_i64().unwrap_or(0) + CODE_TTL > now)
        .cloned()
        .context(
            "not found: no device is waiting with that code here (codes work for 10 minutes)",
        )?;
    let mut list = v["allowed"].as_array().cloned().unwrap_or_default();
    list.retain(|a| a["device"] != hit["device"]);
    list.push(json!({"device": hit["device"], "name": hit["name"], "at": now}));
    v["allowed"] = json!(list);
    v["pending"] = json!(pending
        .into_iter()
        .filter(|p| p["device"] != hit["device"])
        .collect::<Vec<_>>());
    save(c, &v)?;
    Ok(json!({"allowed": hit["device"], "name": hit["name"]}))
}

/// `terminal_revoke {device}`, on the machine.
fn revoke(c: &Client, device: &str) -> Result<Value> {
    let mut v = load(c)?;
    let mut list = v["allowed"].as_array().cloned().unwrap_or_default();
    let before = list.len();
    list.retain(|a| a["device"] != device);
    ensure!(
        list.len() < before,
        "not found: that device isn't allowed here"
    );
    v["allowed"] = json!(list);
    save(c, &v)?;
    Ok(json!({"revoked": device}))
}

// MARK: the machine

/// What a worker says about terminals in its node offer.
pub fn offer(on: bool) -> Value {
    if !cfg!(unix) {
        return json!({"on": false, "reason": "Terminals need macOS or Linux on this machine for now."});
    }
    if on {
        json!({"on": true})
    } else {
        json!({"on": false, "reason": "Terminals are off on this machine. Start its worker with terminals=on."})
    }
}

/// Serves terminals for this machine until the process ends. Runs in its
/// own thread beside the worker's loop.
#[cfg(unix)]
pub fn serve(c: &Client) -> Result<()> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    let sess = c.require_session()?;
    let open: Arc<Mutex<HashMap<String, pty::Pty>>> = Default::default();
    std::thread::scope(|scope| loop {
        let work = match c.get(&sess, "/v1/terminals/node?wait=25", Duration::from_secs(40)) {
            Ok(w) => w,
            Err(e) => {
                let m = format!("{e:#}");
                if m.contains("not found") || m.contains("404") {
                    eprintln!(
                        "blastfurnace worker: this server has no terminals (feature terminals)"
                    );
                    return Ok(());
                }
                eprintln!("blastfurnace worker: terminals: {m}");
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        for o in work["open"].as_array().into_iter().flatten() {
            let id = o["id"].as_str().unwrap_or("").to_string();
            let answer = |b: Value| {
                let _ = c.post(&sess, &format!("/v1/terminals/{}/answer", enc(&id)), &b);
            };
            let device = o["from_device"].as_str().unwrap_or("");
            let name = o["from_name"].as_str().unwrap_or("a device");
            match allowed(c, device) {
                Ok(true) => {}
                Ok(false) => match ask(c, device, name) {
                    Ok(code) => {
                        eprintln!(
                            "blastfurnace worker: {name} asks to open a terminal here. If it shows the code {} {}, allow it on this machine with:\n    blastfurnace terminal_allow code={code}",
                            &code[..4],
                            &code[4..]
                        );
                        answer(json!({"state": "needs_approval", "code": code}));
                        continue;
                    }
                    Err(e) => {
                        answer(
                            json!({"state": "refused", "reason": format!("couldn't keep the request: {e:#}")}),
                        );
                        continue;
                    }
                },
                Err(e) => {
                    answer(json!({"state": "refused", "reason": format!("{e:#}")}));
                    continue;
                }
            }
            let dir = match o["run"].as_str() {
                Some(run) => match crate::worktree::folder_of(c, run) {
                    Ok(Some(d)) => d,
                    Ok(None) => {
                        answer(
                            json!({"state": "refused", "reason": "that run has no working copy on this machine"}),
                        );
                        continue;
                    }
                    Err(e) => {
                        answer(json!({"state": "refused", "reason": format!("{e:#}")}));
                        continue;
                    }
                },
                None => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/")),
            };
            let cols = o["cols"].as_u64().unwrap_or(80) as u16;
            let rows = o["rows"].as_u64().unwrap_or(25) as u16;
            let (p, reader) = match pty::Pty::start(&dir, cols, rows) {
                Ok(x) => x,
                Err(e) => {
                    answer(
                        json!({"state": "refused", "reason": format!("couldn't start a shell: {e:#}")}),
                    );
                    continue;
                }
            };
            let title = p.title.clone();
            open.lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), p);
            answer(json!({"state": "open", "isolated": false, "can_write": true, "title": title}));
            eprintln!(
                "blastfurnace worker: opened a terminal for {name} in {}",
                dir.display()
            );
            let (open, sess) = (open.clone(), sess.clone());
            scope.spawn(move || pump(c, &sess, &id, reader, &open));
        }
        let mut map = open.lock().unwrap_or_else(|e| e.into_inner());
        for i in work["input"].as_array().into_iter().flatten() {
            if let (Some(p), Ok(d)) = (
                map.get_mut(i["id"].as_str().unwrap_or("")),
                b64().decode(i["data"].as_str().unwrap_or("")),
            ) {
                p.write(&d);
            }
        }
        for r in work["resize"].as_array().into_iter().flatten() {
            if let Some(p) = map.get(r["id"].as_str().unwrap_or("")) {
                p.resize(
                    r["cols"].as_u64().unwrap_or(80) as u16,
                    r["rows"].as_u64().unwrap_or(25) as u16,
                );
            }
        }
        for id in work["close"].as_array().into_iter().flatten() {
            if let Some(p) = map.get(id.as_str().unwrap_or("")) {
                p.hang_up();
            }
        }
    })
}

#[cfg(not(unix))]
pub fn serve(_c: &Client) -> Result<()> {
    bail!("terminals need macOS or Linux on this machine for now")
}

/// Sends a shell's output to the server until it ends, then says so.
#[cfg(unix)]
fn pump(
    c: &Client,
    sess: &Session,
    id: &str,
    mut reader: std::fs::File,
    open: &std::sync::Mutex<std::collections::HashMap<String, pty::Pty>>,
) {
    use std::io::Read;
    let path = format!("/v1/terminals/{}/output", enc(id));
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if c.post(sess, &path, &json!({"data": b64().encode(&buf[..n])}))
                    .is_err()
                {
                    // The server forgot it (or is gone): end the shell.
                    if let Some(p) = open.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
                        p.hang_up();
                    }
                }
            }
        }
    }
    let exit = open
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(id)
        .and_then(|mut p| p.wait());
    let _ = c.post(
        sess,
        &path,
        &json!({"data": "", "running": false, "exit": exit}),
    );
}

#[cfg(unix)]
mod pty {
    use anyhow::{bail, Context, Result};
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    pub struct Pty {
        master: File,
        child: Child,
        pub title: String,
    }

    fn size(cols: u16, rows: u16) -> libc::winsize {
        libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }

    impl Pty {
        /// Starts the account's shell in `dir`; answers it and a reader of
        /// its output.
        pub fn start(dir: &Path, cols: u16, rows: u16) -> Result<(Pty, File)> {
            let (mut m, mut s) = (0, 0);
            let mut ws = size(cols, rows);
            // Linux takes the size by const pointer, macOS by mut.
            #[allow(clippy::unnecessary_mut_passed)]
            // SAFETY: openpty fills two descriptors we then own.
            let rc = unsafe {
                libc::openpty(
                    &mut m,
                    &mut s,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut ws,
                )
            };
            if rc != 0 {
                bail!("openpty failed: {}", std::io::Error::last_os_error());
            }
            // SAFETY: both were just opened and nothing else owns them.
            let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
            let shell = std::env::var("SHELL")
                .ok()
                .filter(|x| x.starts_with('/'))
                .unwrap_or_else(|| {
                    if cfg!(target_os = "macos") {
                        "/bin/zsh".into()
                    } else {
                        "/bin/sh".into()
                    }
                });
            let title = Path::new(&shell)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "shell".into());
            let mut cmd = Command::new(&shell);
            cmd.arg("-l")
                .current_dir(dir)
                .env("TERM", "xterm-256color")
                .env_remove("BLASTFURNACE_KEY")
                .stdin(Stdio::from(slave.try_clone()?))
                .stdout(Stdio::from(slave.try_clone()?))
                .stderr(Stdio::from(slave));
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = cmd.spawn().with_context(|| format!("starting {shell}"))?;
            let master = File::from(master);
            let reader = master.try_clone()?;
            Ok((
                Pty {
                    master,
                    child,
                    title,
                },
                reader,
            ))
        }

        pub fn write(&mut self, d: &[u8]) {
            let _ = self.master.write_all(d);
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            let ws = size(cols, rows);
            // SAFETY: an ioctl on a descriptor we own, with a valid winsize.
            unsafe {
                libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws);
            }
        }

        /// Ends the shell and what it started (its process group).
        pub fn hang_up(&self) {
            let pid = self.child.id() as i32;
            // SAFETY: signals to the group this shell leads.
            unsafe {
                libc::kill(-pid, libc::SIGHUP);
            }
        }

        pub fn wait(&mut self) -> Option<i32> {
            self.child.wait().ok().and_then(|s| s.code())
        }
    }

    impl Drop for Pty {
        fn drop(&mut self) {
            if matches!(self.child.try_wait(), Ok(None)) {
                self.hang_up();
                let _ = self.child.wait();
            }
        }
    }
}
