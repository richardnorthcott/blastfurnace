// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Where a run's agent asks for a secret and finds the answer: a folder in
//! the run's own home, outside its working copy, that `BLASTFURNACE_SECRETS`
//! names.
//!
//! | File | Who writes it | What it is |
//! | --- | --- | --- |
//! | `NAME.ask` | the agent | what the secret is for, one line |
//! | `NAME.state` | the worker | `pending`, `granted`, `declined`, `expired`, or `refused: …` |
//! | `NAME` | the worker | the value |
//!
//! The key that opens an answer is only in the worker's memory, so after a
//! restart nothing can open it. The values go when the run ends; what a
//! worker that was killed left goes when the next one starts ([`sweep`]).

use super::{kept, offered, send, take, Now};
use crate::Client;
use anyhow::Result;
use blastfurnace_proto::secrets::{check_name, About, Ask, Form};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The variable that names the folder.
pub const VAR: &str = "BLASTFURNACE_SECRETS";
/// How often the server is asked whether there is an answer.
const EVERY: Duration = Duration::from_secs(2);
/// Requests an agent may make in one run, refused ones included.
const MAX: usize = 40;

pub struct Desk<'a> {
    c: &'a Client,
    run: String,
    post: String,
    space: String,
    agent: String,
    /// Names the run's agent already has a variable for.
    taken: Vec<String>,
    dir: PathBuf,
    #[cfg(unix)]
    folder: Option<super::folder::Folder>,
    /// Held while this worker is alive, so [`sweep`] leaves the run alone.
    _alive: Option<std::fs::File>,
    alive_at: PathBuf,
    waiting: BTreeMap<String, (Ask, Zeroizing<Vec<u8>>)>,
    given: Vec<(String, Form, Zeroizing<String>)>,
    asked: usize,
    looked: Instant,
}

fn marker(c: &Client, run: &str) -> PathBuf {
    c.dir().join("work").join(format!(".{run}.desk"))
}

impl<'a> Desk<'a> {
    /// Opens a desk in `home`, the run's own home folder, before its agent
    /// starts. `taken`: the variables the agent has. `group`: its agent has
    /// an operating-system account of its own, in the folder's group.
    pub fn open(
        c: &'a Client,
        run: &Value,
        space: &str,
        home: &Path,
        taken: Vec<String>,
        group: bool,
    ) -> Desk<'a> {
        let id = run["id"].as_str().unwrap_or("").to_string();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut d = Desk {
            c,
            post: run["post"].as_str().unwrap_or("").into(),
            space: space.into(),
            agent: run["agent"]["id"].as_str().unwrap_or("").into(),
            taken,
            dir: home.join("secrets"),
            #[cfg(unix)]
            folder: None,
            _alive: None,
            alive_at: marker(c, &id),
            run: id,
            waiting: Default::default(),
            given: vec![],
            asked: 0,
            looked: Instant::now(),
        };
        #[cfg(unix)]
        if offered(c) {
            if let Err(e) = d.set_up(home, group) {
                eprintln!(
                    "blastfurnace worker: run {}: its agent can't ask for secrets: {e:#}",
                    d.run
                );
                d.folder = None;
            }
        }
        #[cfg(not(unix))]
        let _ = (group, offered(c));
        d
    }

    #[cfg(unix)]
    fn set_up(&mut self, home: &Path, group: bool) -> Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let f = std::fs::File::create(&self.alive_at)?;
        f.try_lock()?;
        self._alive = Some(f);
        super::remove(&self.dir)?;
        std::fs::create_dir(&self.dir)?;
        // The agent writes here too; no one else reads it.
        let (dir, file) = if group {
            (0o770, 0o640)
        } else {
            (0o700, 0o600)
        };
        if group {
            let gid = std::fs::metadata(home)?.gid();
            std::os::unix::fs::chown(&self.dir, None, Some(gid))?;
        }
        // The group's id stays on what's made inside (Linux; macOS does
        // that anyway).
        let keep = if group { 0o2000 } else { 0 };
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(dir | keep))?;
        self.folder = Some(super::folder::Folder::open(&self.dir, file)?);
        Ok(())
    }

    fn on(&self) -> bool {
        #[cfg(unix)]
        return self.folder.is_some();
        #[cfg(not(unix))]
        false
    }

    /// The folder's variable, when the agent can ask.
    pub fn var(&self) -> Option<(String, String)> {
        self.on()
            .then(|| (VAR.to_string(), self.dir.display().to_string()))
    }

    /// What the agent is told, for its prompt.
    pub fn note(&self) -> Option<String> {
        self.on().then(|| {
            format!(
                "# If you need a key or password\nDon't ask for one in your answer, and don't look for one elsewhere. Write what it's for, in one line, to a file in the folder {VAR} names, called after it in capitals:\n\
                 \x20   printf '%s' 'To deploy the site' > \"${VAR}/DEPLOY_KEY.ask\"\n\
                 The person you work for sees it privately and may say no. Read `${VAR}/DEPLOY_KEY.state` every few seconds: `pending`, `granted`, `declined`, `expired`, or `refused` and why. Once granted, the value is in the file `${VAR}/DEPLOY_KEY`, for commands to read. Never print it, post it or copy it: it's gone when your run ends.\n"
            )
        })
    }

    /// How each secret asked for stands, for an agent that stopped to wait.
    pub fn news(&self) -> Option<String> {
        #[cfg(unix)]
        {
            let f = self.folder.as_ref()?;
            let lines: Vec<String> = f
                .names()
                .ok()?
                .iter()
                .filter_map(|n| {
                    let name = n.strip_suffix(".state")?;
                    let s = f.read(n, 4096).ok()?;
                    Some(match s.trim() {
                        "granted" => {
                            format!(
                                "{name}: granted, in the file ${VAR}/{name} ({}/{name})",
                                self.dir.display()
                            )
                        }
                        s => format!("{name}: {s}"),
                    })
                })
                .collect();
            Some(format!("The secrets you asked for:\n{}", lines.join("\n")))
        }
        #[cfg(not(unix))]
        None
    }

    /// Whether the run waits for an answer.
    pub fn waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Variables for commands started from now on.
    pub fn env(&self) -> impl Iterator<Item = (&str, &str)> {
        self.given
            .iter()
            .filter(|(_, f, _)| *f == Form::Env)
            .map(|(k, _, v)| (k.as_str(), v.as_str()))
    }

    /// Takes new requests and answers. `true` when the run began or stopped
    /// waiting.
    pub fn tick(&mut self) -> bool {
        #[cfg(unix)]
        {
            let before = self.waiting();
            if let Err(e) = self.look() {
                eprintln!("blastfurnace worker: run {}: secrets: {e:#}", self.run);
            }
            before != self.waiting()
        }
        #[cfg(not(unix))]
        false
    }

    #[cfg(unix)]
    fn look(&mut self) -> Result<()> {
        let Some(f) = &self.folder else { return Ok(()) };
        let state = |name: &str, s: &str| f.put(&format!("{name}.state"), s.as_bytes());
        for file in f.names()? {
            let Some(name) = file.strip_suffix(".ask") else {
                continue;
            };
            if check_name(name).is_err() && name.len() > 80 {
                f.remove(&file)?;
                continue;
            }
            let purpose = f.read(&file, 4096);
            if purpose.as_ref().is_ok_and(|p| p.trim().is_empty()) {
                // Made and not written yet.
                continue;
            }
            f.remove(&file)?;
            if self.waiting.contains_key(name) {
                continue;
            }
            self.asked += 1;
            let sent = purpose.and_then(|purpose| {
                check_name(name)?;
                anyhow::ensure!(
                    self.asked <= MAX,
                    "too many: this run has asked for too many secrets"
                );
                anyhow::ensure!(
                    !self.taken.iter().any(|t| t == name)
                        && !self.given.iter().any(|(n, _, _)| n == name),
                    "invalid: this run already has {name}"
                );
                send(
                    self.c,
                    &self.c.require_session()?,
                    &About {
                        run: &self.run,
                        space: &self.space,
                        post: &self.post,
                        agent: &self.agent,
                        name,
                        purpose: &purpose,
                    },
                )
            });
            match sent {
                Ok(x) => {
                    state(name, "pending")?;
                    self.waiting.insert(name.to_string(), x);
                }
                Err(e) => {
                    let why = e.to_string().replace(['\n', '\r'], " ");
                    state(name, &format!("refused: {why}"))?;
                }
            }
        }
        if self.waiting.is_empty() || self.looked.elapsed() < EVERY {
            return Ok(());
        }
        self.looked = Instant::now();
        let sess = self.c.require_session()?;
        let mut done = vec![];
        for (name, (ask, seed)) in &self.waiting {
            match take(self.c, &sess, ask, seed) {
                Ok(Now::Pending) => {}
                Ok(Now::Granted(form, value)) => {
                    // The value first, so it's there when the state says so.
                    f.put(name, value.as_bytes())?;
                    state(name, "granted")?;
                    self.given.push((name.clone(), form, value));
                    done.push(name.clone());
                }
                Ok(Now::Closed(s)) => {
                    state(name, if s == "lost" { "expired" } else { s })?;
                    done.push(name.clone());
                }
                // The server couldn't be asked: try again.
                Err(_) => {}
                Ok(Now::Refused(e)) => {
                    eprintln!(
                        "blastfurnace worker: run {}: an answer was refused: {e}",
                        self.run
                    );
                    state(name, "refused: the answer couldn't be opened; ask again")?;
                    done.push(name.clone());
                }
            }
        }
        for n in done {
            self.waiting.remove(&n);
        }
        Ok(())
    }

    /// Removes the values, once the agent has ended. What leaves this device
    /// is still cleaned of them until this is dropped.
    pub fn close(&mut self) {
        #[cfg(unix)]
        if let Some(f) = self.folder.take() {
            // By the folder held since the start, wherever it is now.
            for (n, _, _) in &self.given {
                if let Err(e) = f.remove(n) {
                    eprintln!("blastfurnace worker: run {}: {e:#}", self.run);
                }
            }
            if let Err(e) = super::remove(&self.dir) {
                eprintln!("blastfurnace worker: run {}: {e:#}", self.run);
            }
        }
        self.waiting.clear();
        self.given.clear();
    }
}

impl Drop for Desk<'_> {
    fn drop(&mut self) {
        self.close();
        kept(self.c).values.remove(&self.run);
        if self._alive.take().is_some() {
            let _ = std::fs::remove_file(&self.alive_at);
        }
    }
}

/// When a worker starts: removes the homes of runs whose worker was killed,
/// with any values in them.
pub fn sweep(c: &Client) -> Result<()> {
    let work = c.dir().join("work");
    let Ok(all) = std::fs::read_dir(&work) else {
        return Ok(());
    };
    for e in all.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let Some(run) = n.strip_prefix('.').and_then(|n| n.strip_suffix(".desk")) else {
            continue;
        };
        let f = std::fs::File::open(e.path())?;
        if f.try_lock().is_err() {
            // Another worker of this library is on it.
            continue;
        }
        super::remove(&work.join(format!(".{run}.home")))?;
        std::fs::remove_file(e.path())?;
    }
    super::tidy(c)
}

/// `blastfurnace secret_request` from inside a run: through the run's folder
/// `dir`, with no library or server. Answers as `secret_status` does.
pub fn ask_in(dir: &Path, name: &str, purpose: &str, wait: Duration) -> Result<Value> {
    check_name(name)?;
    let path = dir.join(name);
    let state_at = dir.join(format!("{name}.state"));
    let until = Instant::now() + wait;
    let read = || {
        std::fs::read_to_string(&state_at)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    if !matches!(read().as_str(), "pending" | "granted") {
        let _ = std::fs::remove_file(&state_at);
        // Whole at once: the worker may look at any time.
        let tmp = dir.join(format!(".{name}.new"));
        std::fs::write(&tmp, purpose)?;
        std::fs::rename(&tmp, dir.join(format!("{name}.ask")))?;
    }
    loop {
        let s = read();
        if !matches!(s.as_str(), "" | "pending") || Instant::now() >= until {
            let mut v = serde_json::json!({"name": name, "state": if s.is_empty() { "pending" } else { s.split(':').next().unwrap_or("") }});
            if let Some((_, why)) = s.split_once(": ") {
                v["reason"] = why.into();
            }
            if s == "granted" {
                v["path"] = path.display().to_string().into();
            }
            return Ok(v);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Used inside a run, whose folder is `dir`: what an agent sends with
/// `blastfurnace` itself is cleaned of the values there too.
pub fn guard(c: &Client, dir: &Path) {
    kept(c).folder = Some(dir.to_path_buf());
}

/// The values in a run's folder.
pub(super) fn values(dir: &Path) -> Vec<Zeroizing<String>> {
    let Ok(all) = std::fs::read_dir(dir) else {
        return vec![];
    };
    all.flatten()
        .filter(|e| check_name(&e.file_name().to_string_lossy()).is_ok())
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .map(Zeroizing::new)
        .collect()
}
