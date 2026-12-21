// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sandboxes on this machine: one container for each run, made with Docker
//! or Apple's `container`.
//!
//! The container gets nothing of the machine: no folder is mounted, not
//! the home folder nor Docker's socket, and no port is published. It runs
//! as a user that isn't root, with no capabilities, a limit on processors,
//! memory and processes, and it ends by itself (`sleep`, then `--rm`) if
//! nobody ends it. Files go in and out through `exec`'s stdin and stdout.

use super::{Cmd, CreateError, Deleted, Output, Provider, Size, Spec, Status};
use anyhow::{anyhow, bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const HOME: &str = "/tmp/home";
/// Who the agent is inside: never root.
const USER: &str = "1000:1000";

/// The most processes a Docker sandbox may have.
/// `policy::SANDBOX_PIDS`, as an argument.
const PIDS_ARG: &str = "1024";
const _: () = assert!(blastfurnace_proto::policy::SANDBOX_PIDS == 1024);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Docker,
    /// Apple's `container`: each one is a small virtual machine.
    Apple,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Docker => "docker",
            Engine::Apple => "container",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "docker" => Engine::Docker,
            "container" | "apple" => Engine::Apple,
            _ => bail!("invalid: sandbox is docker, container (Apple's) or auto, not {s}"),
        })
    }

    /// Whether `network: "none"` is really no network. Apple's tool has no
    /// way to say so that we could check.
    pub fn can_be_offline(self) -> bool {
        self == Engine::Docker
    }
}

/// Containers on this machine.
pub struct Containers {
    engine: Engine,
    bin: String,
    image: String,
    /// The start of the names this node gives its containers.
    prefix: String,
    running: Mutex<HashMap<String, Child>>,
}

/// The most a command's output may be before the rest is dropped.
const MAX_OUT: usize = 8 * 1024 * 1024;

fn read_all(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = MAX_OUT.saturating_sub(out.len()).min(n);
            out.extend_from_slice(&buf[..room]);
        }
        out
    })
}

impl Containers {
    /// `node` is this device's id, so two nodes on one machine keep to
    /// their own containers.
    pub fn new(engine: Engine, bin: &str, image: &str, node: &str) -> Self {
        Self {
            engine,
            bin: bin.into(),
            image: image.into(),
            prefix: format!("bf-{}-", &hex::encode(Sha256::digest(node))[..8]),
            running: Mutex::default(),
        }
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// Runs the container tool. `env` is given to the tool itself.
    fn tool(
        &self,
        args: &[&str],
        env: &[(String, String)],
        stdin: &[u8],
        timeout: Duration,
    ) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let mut child = Command::new(&self.bin)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("couldn't start {}", self.bin))?;
        let out = read_all(child.stdout.take().context("no stdout")?);
        let err = read_all(child.stderr.take().context("no stderr")?);
        let mut to = child.stdin.take().context("no stdin")?;
        let data = stdin.to_vec();
        let feed = std::thread::spawn(move || {
            let _ = to.write_all(&data);
        });
        let began = Instant::now();
        let code = loop {
            if let Some(st) = child.try_wait()? {
                break st.code().unwrap_or(-1);
            }
            if began.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                bail!("{} {} took too long", self.bin, args[0]);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = feed.join();
        Ok((
            code,
            out.join().unwrap_or_default(),
            err.join().unwrap_or_default(),
        ))
    }

    fn exec_args(&self, id: &str, cmd: &Cmd) -> Vec<String> {
        let mut a: Vec<String> = ["exec", "-i", "--user", USER, "-e"]
            .iter()
            .map(|x| x.to_string())
            .collect();
        a.push(format!("HOME={HOME}"));
        for (k, _) in &cmd.env {
            // The name alone: the tool takes the value from its own
            // environment, so it's never in a command line.
            a.push("-e".into());
            a.push(k.clone());
        }
        a.extend([id.to_string(), "sh".into(), "-c".into(), cmd.script.clone()]);
        a
    }

    fn exec(&self, id: &str, cmd: &Cmd) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let args = self.exec_args(id, cmd);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.tool(
            &args,
            &cmd.env,
            &cmd.stdin,
            Duration::from_secs(cmd.timeout_s.max(10)),
        )
    }

    fn names(&self) -> Result<Vec<String>> {
        let args: &[&str] = match self.engine {
            Engine::Docker => &["ps", "-a", "--format", "{{.Names}}"],
            Engine::Apple => &["list", "--all", "--quiet"],
        };
        let (code, out, err) = self.tool(args, &[], b"", Duration::from_secs(30))?;
        ensure!(
            code == 0,
            "{} doesn't answer: {}",
            self.bin,
            String::from_utf8_lossy(&err).trim()
        );
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|n| n.starts_with(&self.prefix))
            .collect())
    }

    /// Whether the tool is there and answers.
    pub fn check(&self) -> Result<()> {
        self.names().map(|_| ())
    }

    /// Ends every container this node left behind (a crash, a power cut).
    pub fn clean(&self) -> Result<usize> {
        let names = self.names()?;
        for n in &names {
            self.delete(n, None)?;
        }
        Ok(names.len())
    }
}

impl Provider for Containers {
    fn kind(&self) -> &'static str {
        "local"
    }

    fn sizes(&self) -> Vec<Size> {
        local_sizes()
    }

    fn home(&self) -> String {
        HOME.into()
    }

    fn create(&self, spec: &Spec) -> Result<String, CreateError> {
        let refused = |e: anyhow::Error| CreateError::Refused(e);
        if !spec
            .tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(refused(anyhow!("bad sandbox id")));
        }
        if spec.offline && !self.engine.can_be_offline() {
            return Err(refused(anyhow!(
                "unsupported: Apple's container tool can't run with no network"
            )));
        }
        let name = format!("{}{}", self.prefix, spec.tag);
        let cpus = spec.cpus.to_string();
        let memory = format!("{}g", spec.memory_gb as i64);
        let end = format!("mkdir -p {HOME} && exec sleep {}", spec.lifetime_s);
        let mut a: Vec<&str> = vec![
            "run", "-d", "--rm", "--name", &name, "--user", USER, "--cpus", &cpus, "--memory",
            &memory,
        ];
        if self.engine == Engine::Docker {
            a.extend([
                "--memory-swap",
                &memory,
                "--pids-limit",
                PIDS_ARG,
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges",
                "--network",
                if spec.offline { "none" } else { "bridge" },
            ]);
        }
        // `sleep` becomes the first process, which nothing inside can end.
        a.extend(["--entrypoint", "sh", &self.image, "-c", &end]);
        // The first run may have to fetch the image.
        match self.tool(&a, &[], b"", Duration::from_secs(900)) {
            Ok((0, ..)) => Ok(name),
            Ok((_, _, err)) => Err(refused(anyhow!(
                "{} couldn't start a container: {}",
                self.bin,
                String::from_utf8_lossy(&err)
                    .trim()
                    .chars()
                    .take(300)
                    .collect::<String>()
            ))),
            Err(e) => Err(CreateError::Unsure(e)),
        }
    }

    fn find(&self, tag: &str) -> Result<Option<String>> {
        let name = format!("{}{tag}", self.prefix);
        Ok(self.names()?.into_iter().find(|n| *n == name))
    }

    fn list(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .names()?
            .into_iter()
            .map(|n| (n.clone(), n[self.prefix.len()..].to_string()))
            .collect())
    }

    fn status(&self, id: &str) -> Result<Status> {
        if !self.names()?.iter().any(|n| n == id) {
            return Ok(Status::Missing);
        }
        Ok(match self.exec(id, &Cmd::new("cd \"$HOME\"")) {
            Ok((0, ..)) => Status::Ready,
            _ => Status::Starting,
        })
    }

    fn run(&self, id: &str, cmd: &Cmd) -> Result<Output> {
        let (code, out, err) = self.exec(id, cmd)?;
        Ok(Output {
            code,
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        })
    }

    fn start(&self, id: &str, cmd: &Cmd) -> Result<String> {
        let child = Command::new(&self.bin)
            .args(self.exec_args(id, cmd))
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("couldn't start {}", self.bin))?;
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.into(), child);
        Ok(id.into())
    }

    fn poll(&self, _id: &str, handle: &str) -> Result<Option<i32>> {
        let mut r = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let c = r.get_mut(handle).context("the agent is gone")?;
        Ok(c.try_wait()?.map(|s| s.code().unwrap_or(-1)))
    }

    fn kill(&self, _id: &str, handle: &str) -> Result<()> {
        if let Some(mut c) = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(handle)
        {
            let _ = c.kill();
            let _ = c.wait();
        }
        Ok(())
    }

    fn put(&self, id: &str, path: &str, bytes: &[u8]) -> Result<()> {
        let (code, _, err) = self.exec(
            id,
            &Cmd {
                script: format!("cat > '{}'", path.replace('\'', "")),
                stdin: bytes.to_vec(),
                timeout_s: 120,
                env: vec![],
            },
        )?;
        ensure!(
            code == 0,
            "couldn't write a file in the container: {}",
            String::from_utf8_lossy(&err).trim()
        );
        Ok(())
    }

    fn get(&self, id: &str, path: &str, max: usize) -> Result<Option<Vec<u8>>> {
        let (code, out, _) = self.exec(
            id,
            &Cmd::new(format!(
                "head -c {} '{}'",
                max.min(MAX_OUT - 1) + 1,
                path.replace('\'', "")
            )),
        )?;
        ensure!(code == 0, "couldn't read a file in the container");
        Ok((out.len() <= max).then_some(out))
    }

    /// The container was started with the longest time there is.
    fn extend(&self, _id: &str, _lifetime_s: u64) -> Result<()> {
        Ok(())
    }

    fn stop(&self, id: &str) -> Result<()> {
        self.delete(id, None).map(|_| ())
    }

    fn delete(&self, id: &str, _pending: Option<&str>) -> Result<Deleted> {
        let verb = match self.engine {
            Engine::Docker => "rm",
            Engine::Apple => "delete",
        };
        let r = self.tool(&[verb, "--force", id], &[], b"", Duration::from_secs(60));
        // What counts is whether it's still there.
        if !self.names()?.iter().any(|n| n == id) {
            return Ok(Deleted::Confirmed);
        }
        match r {
            Err(e) => Err(e),
            Ok((_, _, err)) => bail!(
                "{} couldn't delete the container: {}",
                self.bin,
                String::from_utf8_lossy(&err).trim()
            ),
        }
    }

    fn charge(&self, _id: &str) -> Result<Option<i64>> {
        Ok(Some(0))
    }
}

/// What a node offers: free.
pub fn local_sizes() -> Vec<Size> {
    [
        ("small", 1.0, 2.0),
        ("default", 2.0, 4.0),
        ("large", 4.0, 8.0),
    ]
    .into_iter()
    .map(|(id, cpus, memory_gb)| Size {
        id: id.into(),
        label: format!("{cpus} CPU, {memory_gb} GB"),
        cpus,
        memory_gb,
        micros_per_hour: Some(0),
    })
    .collect()
}
