// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The ACP client methods a node serves an agent: `fs/read_text_file`,
//! `fs/write_text_file` and `terminal/*`, all inside the run's folder.
//!
//! A path must be absolute, may not contain `..`, and must resolve (after
//! following every symlink) inside the folder; a file to write that doesn't
//! exist yet is made under an existing folder that resolves inside it.
//! Reads and writes are capped in size, and terminals in output. Terminal
//! commands start in the agent's process group, so pausing or stopping the
//! run reaches them too.

use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// At most this many terminals at once per run.
const MAX_TERMINALS: usize = 8;

pub(crate) struct Sandbox {
    /// The run's folder, as given and resolved.
    given: PathBuf,
    pub root: PathBuf,
    pub max_file: u64,
    pub max_output: usize,
    /// The run's isolation: terminals start inside it too.
    pub iso: Option<std::sync::Arc<crate::isolation::Wrapper>>,
}

impl Sandbox {
    pub fn new(root: &Path, max_file: u64, max_output: usize) -> Result<Sandbox> {
        let canon = root
            .canonicalize()
            .with_context(|| format!("the run's folder {} isn't there", root.display()))?;
        ensure!(canon.is_dir(), "the run's folder isn't a folder");
        Ok(Sandbox {
            given: root.to_path_buf(),
            root: canon,
            max_file,
            max_output,
            iso: None,
        })
    }

    /// `p` inside the folder: absolute, no `..`, under the folder (as given
    /// or resolved). Not yet checked for symlinks.
    fn lexical(&self, p: &str) -> Result<PathBuf> {
        let path = Path::new(p);
        ensure!(path.is_absolute(), "outside: paths must be absolute");
        ensure!(
            !path.components().any(|c| matches!(c, Component::ParentDir)),
            "outside: paths may not contain .."
        );
        let rel = path
            .strip_prefix(&self.root)
            .or_else(|_| path.strip_prefix(&self.given))
            .map_err(|_| anyhow!("outside: {p} isn't in this run's folder"))?;
        Ok(self.root.join(rel))
    }

    /// `real` is in a folder the agent's policy lets it read or write:
    /// this process does the file work, outside the run's isolation.
    fn allowed(&self, real: &Path, write: bool) -> Result<()> {
        // Git's own files are for Git to write: some name commands it runs,
        // also for the node's owner.
        ensure!(
            !write
                || !real
                    .strip_prefix(&self.root)
                    .unwrap_or(real)
                    .components()
                    .any(|c| c.as_os_str().eq_ignore_ascii_case(".git")),
            "outside: Git's own files aren't written this way"
        );
        let Some(iso) = &self.iso else { return Ok(()) };
        let f = &iso.enforced.files;
        let Some(list) = (if write { &f.write } else { &f.read }) else {
            return Ok(());
        };
        ensure!(
            crate::isolation::under(&self.root, list)
                .iter()
                .any(|d| real.starts_with(d)),
            "outside: this agent's policy doesn't let it {} there",
            if write { "write" } else { "read" }
        );
        Ok(())
    }

    fn inside(&self, real: &Path) -> Result<()> {
        ensure!(
            real.starts_with(&self.root),
            "outside: that path leads out of this run's folder"
        );
        Ok(())
    }

    /// An existing file to read, symlinks followed and checked.
    pub fn for_read(&self, p: &str) -> Result<PathBuf> {
        let path = self.lexical(p)?;
        let real = path.canonicalize().map_err(|_| anyhow!("not found: {p}"))?;
        self.inside(&real)?;
        self.allowed(&real, false)?;
        ensure!(real.is_file(), "not a file: {p}");
        Ok(real)
    }

    /// Where to write `p`: the resolved file if it exists, else a new one
    /// under the deepest existing folder (which must resolve inside), with
    /// the folders in between made.
    pub fn for_write(&self, p: &str) -> Result<PathBuf> {
        let path = self.lexical(p)?;
        if std::fs::symlink_metadata(&path).is_ok() {
            let real = path.canonicalize().map_err(|_| {
                anyhow!("outside: {p} is a link that leads nowhere in this run's folder")
            })?;
            self.inside(&real)?;
            self.allowed(&real, true)?;
            ensure!(real.is_file(), "not a file: {p}");
            return Ok(real);
        }
        let mut base = path.clone();
        let mut rest = Vec::new();
        while std::fs::symlink_metadata(&base).is_err() {
            rest.push(base.file_name().context("bad path")?.to_os_string());
            base = base.parent().context("bad path")?.to_path_buf();
        }
        let mut real = base.canonicalize()?;
        self.inside(&real)?;
        ensure!(real.is_dir(), "not a folder: {}", base.display());
        let mut whole = real.clone();
        whole.extend(rest.iter().rev());
        self.allowed(&whole, true)?;
        let file = rest.remove(0);
        for dir in rest.into_iter().rev() {
            real.push(dir);
            std::fs::create_dir(&real)
                .with_context(|| format!("couldn't make {}", real.display()))?;
        }
        Ok(real.join(file))
    }

    /// `fs/read_text_file {path, line?, limit?}` → `{content}`.
    pub fn read_text_file(&self, params: &Value) -> Result<Value> {
        let p = params["path"].as_str().context("invalid: path")?;
        let real = self.for_read(p)?;
        let size = std::fs::metadata(&real)?.len();
        ensure!(
            size <= self.max_file,
            "too large: {p} is {size} bytes; files up to {} bytes can be read",
            self.max_file
        );
        let bytes = std::fs::read(&real)?;
        let text = String::from_utf8(bytes).map_err(|_| anyhow!("not text: {p}"))?;
        let line = params["line"].as_u64().unwrap_or(1).max(1) as usize;
        let limit = params["limit"].as_u64().map(|l| l as usize);
        let content = if line == 1 && limit.is_none() {
            text
        } else {
            let mut out = String::new();
            for l in text
                .split_inclusive('\n')
                .skip(line - 1)
                .take(limit.unwrap_or(usize::MAX))
            {
                out.push_str(l);
            }
            out
        };
        Ok(json!({ "content": content }))
    }

    /// `fs/write_text_file {path, content}` → `{}`.
    pub fn write_text_file(&self, params: &Value) -> Result<Value> {
        let p = params["path"].as_str().context("invalid: path")?;
        let content = params["content"].as_str().context("invalid: content")?;
        ensure!(
            content.len() as u64 <= self.max_file,
            "too large: files up to {} bytes can be written",
            self.max_file
        );
        let real = self.for_write(p)?;
        std::fs::write(&real, content)?;
        Ok(json!({}))
    }

    /// A folder for a command to start in: the run's folder by default.
    fn dir(&self, cwd: Option<&str>) -> Result<PathBuf> {
        let Some(c) = cwd else {
            return Ok(self.root.clone());
        };
        let real = self
            .lexical(c)?
            .canonicalize()
            .map_err(|_| anyhow!("not found: {c}"))?;
        self.inside(&real)?;
        ensure!(real.is_dir(), "not a folder: {c}");
        Ok(real)
    }
}

struct Output {
    bytes: Vec<u8>,
    truncated: bool,
}

struct Term {
    child: Child,
    out: Arc<Mutex<Output>>,
    exit: Option<Value>,
}

/// The run's terminals.
#[derive(Default)]
pub(crate) struct Terminals {
    next: u64,
    terms: BTreeMap<String, Term>,
}

fn exit_json(st: std::process::ExitStatus) -> Value {
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        st.signal().map(|s| match s {
            1 => "SIGHUP".to_string(),
            2 => "SIGINT".to_string(),
            9 => "SIGKILL".to_string(),
            15 => "SIGTERM".to_string(),
            n => format!("signal {n}"),
        })
    };
    #[cfg(not(unix))]
    let signal: Option<String> = None;
    json!({ "exitCode": st.code(), "signal": signal })
}

impl Terminals {
    /// `terminal/create {command, args?, env?, cwd?, outputByteLimit?}` →
    /// `{terminalId}`. `env` is what the run's agent may see; `group` the
    /// agent's process group.
    pub fn create(
        &mut self,
        sb: &Sandbox,
        params: &Value,
        env: &[(String, String)],
        group: u32,
    ) -> Result<Value> {
        ensure!(
            self.terms.len() < MAX_TERMINALS,
            "busy: at most {MAX_TERMINALS} terminals at once; release one first"
        );
        let command = params["command"].as_str().context("invalid: command")?;
        ensure!(!command.is_empty(), "invalid: command");
        let args: Vec<String> = params["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(str::to_string))
            .collect();
        // The agent's own variables. Around a sandboxed command they are set
        // inside, by `env`: the program that holds the agent never sees them.
        let own: Vec<(&str, &str)> = params["env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e["name"].as_str()?, e["value"].as_str()?)))
            .filter(|(k, _)| !k.is_empty() && !k.contains('='))
            .collect();
        let inside = sb.iso.is_some() && !own.is_empty();
        ensure!(
            !inside
                || (!command.contains('=')
                    && own.iter().all(|(k, _)| k
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_'))),
            "invalid: a variable's name has only letters, digits and _, and a command with variables has no ="
        );
        let cwd = sb.dir(params["cwd"].as_str())?;
        let limit = params["outputByteLimit"]
            .as_u64()
            .map(|l| (l as usize).min(sb.max_output))
            .unwrap_or(sb.max_output);
        let build = |group: Option<u32>| {
            let mut cmd = match &sb.iso {
                Some(w) if inside => {
                    let mut all: Vec<String> =
                        own.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    all.push(match command.starts_with('-') {
                        true => format!("./{command}"),
                        false => command.to_string(),
                    });
                    all.extend(args.iter().cloned());
                    w.command("/usr/bin/env", &all)
                }
                Some(w) => w.command(command, &args),
                None => {
                    let mut c = Command::new(command);
                    c.args(&args);
                    c
                }
            };
            cmd.current_dir(&cwd)
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if !inside {
                cmd.envs(own.iter().copied());
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(group.unwrap_or(0) as i32);
            }
            #[cfg(not(unix))]
            let _ = group;
            cmd
        };
        // In the agent's group, so pause and stop reach it; if that group is
        // gone, its own.
        let mut child = match build(Some(group)).spawn() {
            Ok(c) => c,
            Err(_) => build(None)
                .spawn()
                .with_context(|| format!("couldn't start {command}"))?,
        };
        let out = Arc::new(Mutex::new(Output {
            bytes: Vec::new(),
            truncated: false,
        }));
        let pipes: Vec<Box<dyn Read + Send>> = [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for mut p in pipes {
            let out = out.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = p.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut o) = out.lock() {
                        o.bytes.extend_from_slice(&buf[..n]);
                        if o.bytes.len() > limit {
                            // Keep the end: cut from the front.
                            let cut = o.bytes.len() - limit;
                            o.bytes.drain(..cut);
                            o.truncated = true;
                        }
                    }
                }
            });
        }
        self.next += 1;
        let id = format!("term_{}", self.next);
        self.terms.insert(
            id.clone(),
            Term {
                child,
                out,
                exit: None,
            },
        );
        Ok(json!({ "terminalId": id }))
    }

    fn get(&mut self, params: &Value) -> Result<&mut Term> {
        let id = params["terminalId"]
            .as_str()
            .context("invalid: terminalId")?;
        self.terms
            .get_mut(id)
            .ok_or_else(|| anyhow!("not found: no terminal {id}"))
    }

    /// Its exit status, once it has exited.
    pub fn exited(&mut self, params: &Value) -> Result<Option<Value>> {
        let t = self.get(params)?;
        if t.exit.is_none() {
            if let Some(st) = t.child.try_wait()? {
                t.exit = Some(exit_json(st));
            }
        }
        Ok(t.exit.clone())
    }

    /// `terminal/output` → `{output, truncated, exitStatus?}`.
    pub fn output(&mut self, params: &Value) -> Result<Value> {
        let exit = self.exited(params)?;
        let t = self.get(params)?;
        let o = t.out.lock().map_err(|_| anyhow!("terminal output lost"))?;
        let mut bytes = o.bytes.as_slice();
        // Don't start halfway through a character.
        while !bytes.is_empty() && std::str::from_utf8(bytes).is_err() && (bytes[0] & 0xC0) == 0x80
        {
            bytes = &bytes[1..];
        }
        let mut v = json!({
            "output": String::from_utf8_lossy(bytes),
            "truncated": o.truncated,
        });
        if let Some(e) = exit {
            v["exitStatus"] = e;
        }
        Ok(v)
    }

    /// `terminal/kill`: the command ends; the terminal stays readable.
    pub fn kill(&mut self, params: &Value) -> Result<Value> {
        let t = self.get(params)?;
        let _ = t.child.kill();
        Ok(json!({}))
    }

    /// `terminal/release`: ends the command and forgets the terminal.
    pub fn release(&mut self, params: &Value) -> Result<Value> {
        let id = params["terminalId"]
            .as_str()
            .context("invalid: terminalId")?;
        let mut t = self
            .terms
            .remove(id)
            .ok_or_else(|| anyhow!("not found: no terminal {id}"))?;
        let _ = t.child.kill();
        let _ = t.child.wait();
        Ok(json!({}))
    }

    /// Ends every command (the run is over).
    pub fn kill_all(&mut self) {
        for t in self.terms.values_mut() {
            let _ = t.child.kill();
            let _ = t.child.wait();
        }
        self.terms.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_run_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("run");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "no").unwrap();
        let sb = Sandbox::new(&root, 1000, 1000).unwrap();
        let r = |p: &str| sb.read_text_file(&json!({"path": p}));
        let a = root.join("src/a.txt");
        assert_eq!(
            r(a.to_str().unwrap()).unwrap()["content"],
            "one\ntwo\nthree\n"
        );
        let part = sb
            .read_text_file(&json!({"path": a, "line": 2, "limit": 1}))
            .unwrap();
        assert_eq!(part["content"], "two\n");
        // Out, by .., by a relative path, or by a symlink.
        let out = dir.path().join("secret.txt");
        assert!(r(out.to_str().unwrap()).is_err());
        assert!(r(&format!("{}/../secret.txt", root.display())).is_err());
        assert!(r("src/a.txt").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&out, root.join("link.txt")).unwrap();
            std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
            let e = r(root.join("link.txt").to_str().unwrap()).unwrap_err();
            assert!(e.to_string().starts_with("outside"), "{e}");
            assert!(r(root.join("up/secret.txt").to_str().unwrap()).is_err());
            // Writing through a link out, or into a folder that leads out.
            let w = |p: PathBuf| sb.write_text_file(&json!({"path": p, "content": "x"}));
            assert!(w(root.join("link.txt")).is_err());
            assert!(w(root.join("up/new.txt")).is_err());
            assert!(w(root.join("up/deeper/new.txt")).is_err());
            assert_eq!(std::fs::read_to_string(&out).unwrap(), "no");
            assert!(!dir.path().join("new.txt").exists());
        }
        // Git's own files, there or not.
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::fs::write(root.join(".git/config"), "").unwrap();
        for p in [".git/config", ".git/hooks/pre-push", "new/.GIT/config"] {
            let e = sb
                .write_text_file(&json!({"path": root.join(p), "content": "x"}))
                .unwrap_err();
            assert!(e.to_string().contains("Git's own"), "{p}: {e}");
        }
        assert!(!root.join("new").exists());
        // Writing makes folders inside; too big is refused.
        sb.write_text_file(&json!({"path": root.join("b/c/d.txt"), "content": "hi"}))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("b/c/d.txt")).unwrap(),
            "hi"
        );
        let big = "x".repeat(1001);
        assert!(sb
            .write_text_file(&json!({"path": root.join("big.txt"), "content": big}))
            .is_err());
        std::fs::write(root.join("big.txt"), &big).unwrap();
        assert!(r(root.join("big.txt").to_str().unwrap())
            .unwrap_err()
            .to_string()
            .starts_with("too large"));
    }

    #[cfg(unix)]
    #[test]
    fn terminals_run_in_the_folder_and_keep_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let sb = Sandbox::new(dir.path(), 1000, 10).unwrap();
        let mut t = Terminals::default();
        let env = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
        let id = t
            .create(
                &sb,
                &json!({"command": "/bin/sh", "args": ["-c", "pwd; echo 0123456789abcdef"]}),
                &env,
                0,
            )
            .unwrap()["terminalId"]
            .clone();
        let p = json!({ "terminalId": id });
        let mut done = None;
        for _ in 0..100 {
            done = t.exited(&p).unwrap();
            if done.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(done.unwrap()["exitCode"], 0);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let o = t.output(&p).unwrap();
        assert_eq!(o["truncated"], true, "{o}");
        assert_eq!(o["output"], "789abcdef\n", "{o}");
        // A folder outside is refused.
        assert!(t
            .create(&sb, &json!({"command": "/bin/echo", "cwd": "/"}), &env, 0)
            .is_err());
        t.release(&p).unwrap();
        assert!(t.output(&p).is_err());
    }
}
