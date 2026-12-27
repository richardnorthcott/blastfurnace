// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The JSON-RPC 2.0 side of ACP over stdio: one JSON message per line
//! (newline-delimited, no embedded newlines), both directions.
//!
//! A reader thread turns the agent's stdout into [`Incoming`] messages on a
//! channel; the run's own thread writes requests, notifications and
//! answers. Lines that aren't JSON (an agent printing a banner, say) are
//! kept with stderr for the log, never acted on.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The longest line read from an agent (a file it sends us to write, say).
const MAX_LINE: usize = 16 << 20;
/// How much of an agent's stderr is kept for the log.
const MAX_STDERR: usize = 64 << 10;

/// A message from the agent.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// The agent asks us something (`fs/read_text_file`, …): answer it.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// The answer to one of our requests: `Ok(result)` or `Err(error)`.
    Response {
        id: u64,
        result: std::result::Result<Value, Value>,
    },
    /// Its stdout closed: it quit.
    Closed,
}

/// What is at the other end.
enum Peer {
    /// A program, in its own process group.
    Program {
        child: Child,
        stdin: Option<ChildStdin>,
    },
    /// This node itself, speaking for agents that run elsewhere
    /// ([`super::scion`]). It answers what it couldn't stop.
    Here {
        tx: Option<Sender<Value>>,
        thread: Option<JoinHandle<Vec<String>>>,
    },
}

pub(crate) struct Conn {
    peer: Peer,
    rx: Receiver<Incoming>,
    next_id: u64,
    /// The end of its stderr, and any non-JSON lines it printed.
    pub stderr: Arc<Mutex<Vec<u8>>>,
}

fn keep_tail(buf: &mut Vec<u8>, more: &[u8], max: usize) {
    buf.extend_from_slice(more);
    if buf.len() > max {
        let cut = buf.len() - max;
        buf.drain(..cut);
    }
}

impl Conn {
    /// Starts the agent. `cmd` has its program, arguments, folder and
    /// environment set; this adds the pipes.
    pub fn spawn(mut cmd: Command) -> Result<Conn> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("couldn't start the ACP agent")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let stderr_pipe = child.stderr.take().context("no stderr")?;
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = channel();
        let noise = stderr.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match (&mut r)
                    .take(MAX_LINE as u64 + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if line.len() > MAX_LINE {
                    // Too long to be a message we'd act on: skip to its end.
                    let mut rest = Vec::new();
                    let _ = r.read_until(b'\n', &mut rest);
                    if let Ok(mut n) = noise.lock() {
                        keep_tail(
                            &mut n,
                            b"[a line too long to read was skipped]\n",
                            MAX_STDERR,
                        );
                    }
                    continue;
                }
                let text = String::from_utf8_lossy(&line);
                let t = text.trim();
                if t.is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(t) else {
                    if let Ok(mut n) = noise.lock() {
                        keep_tail(&mut n, format!("{t}\n").as_bytes(), MAX_STDERR);
                    }
                    continue;
                };
                let msg = if let Some(m) = v["method"].as_str() {
                    match v.get("id").filter(|i| !i.is_null()) {
                        Some(id) => Incoming::Request {
                            id: id.clone(),
                            method: m.to_string(),
                            params: v["params"].clone(),
                        },
                        None => Incoming::Notification {
                            method: m.to_string(),
                            params: v["params"].clone(),
                        },
                    }
                } else if let Some(id) = v["id"].as_u64() {
                    Incoming::Response {
                        id,
                        result: match v.get("error").filter(|e| !e.is_null()) {
                            Some(e) => Err(e.clone()),
                            None => Ok(v["result"].clone()),
                        },
                    }
                } else {
                    continue;
                };
                if tx.send(msg).is_err() {
                    return;
                }
            }
            let _ = tx.send(Incoming::Closed);
        });
        let err = stderr.clone();
        std::thread::spawn(move || {
            let mut p = stderr_pipe;
            let mut buf = [0u8; 8192];
            while let Ok(n) = p.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Ok(mut e) = err.lock() {
                    keep_tail(&mut e, &buf[..n], MAX_STDERR);
                }
            }
        });
        Ok(Conn {
            peer: Peer::Program {
                stdin: child.stdin.take(),
                child,
            },
            rx,
            next_id: 0,
            stderr,
        })
    }

    /// An agent that isn't a program here: `f` gets what is sent to it and
    /// says what comes back, until its input closes.
    pub fn here(
        f: impl FnOnce(Receiver<Value>, Sender<Incoming>) -> Vec<String> + Send + 'static,
    ) -> Conn {
        let (tx, inbox) = channel();
        let (out, rx) = channel();
        Conn {
            peer: Peer::Here {
                tx: Some(tx),
                thread: Some(std::thread::spawn(move || f(inbox, out))),
            },
            rx,
            next_id: 0,
            stderr: Default::default(),
        }
    }

    /// The program's process group; None when it isn't one.
    pub fn pid(&self) -> Option<u32> {
        match &self.peer {
            Peer::Program { child, .. } => Some(child.id()),
            Peer::Here { .. } => None,
        }
    }

    /// Suspends the agent and everything it started, or lets it go on.
    pub fn pause(&mut self, on: bool) {
        match self.pid() {
            Some(pid) => signal(pid, if on { "STOP" } else { "CONT" }),
            None => {
                let _ = self.notify(super::scion::PAUSE, json!({ "on": on }));
            }
        }
    }

    /// Ends the agent and everything it started. Answers what couldn't be
    /// stopped.
    pub fn end(&mut self) -> Vec<String> {
        match &mut self.peer {
            Peer::Program { child, stdin } => {
                // Its input closed tells a well-behaved agent to quit.
                *stdin = None;
                let pid = child.id();
                if child.try_wait().ok().flatten().is_none() {
                    signal(pid, "CONT");
                    signal(pid, "TERM");
                    let since = Instant::now();
                    while since.elapsed() < Duration::from_secs(2) {
                        if child.try_wait().ok().flatten().is_some() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                signal(pid, "KILL");
                let _ = child.kill();
                let _ = child.wait();
                vec![]
            }
            Peer::Here { tx, thread } => {
                *tx = None;
                thread
                    .take()
                    .map(|t| {
                        t.join()
                            .unwrap_or_else(|_| vec!["its agents (an error here)".into()])
                    })
                    .unwrap_or_default()
            }
        }
    }

    fn send(&mut self, v: &Value) -> Result<()> {
        let stdin = match &mut self.peer {
            Peer::Program { stdin, .. } => stdin,
            Peer::Here { tx, .. } => {
                let tx = tx.as_ref().context("the agent's input is closed")?;
                return tx.send(v.clone()).context("couldn't write to the agent");
            }
        };
        let stdin = stdin.as_mut().context("the agent's input is closed")?;
        let mut line = serde_json::to_vec(v)?;
        line.push(b'\n');
        stdin
            .write_all(&line)
            .context("couldn't write to the agent")?;
        stdin.flush()?;
        Ok(())
    }

    /// Sends a request; its answer comes back as [`Incoming::Response`]
    /// with the id this returns.
    pub fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    pub fn respond(&mut self, id: &Value, result: Value) {
        let _ = self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    pub fn respond_error(&mut self, id: &Value, code: i64, message: &str) {
        let _ = self.send(
            &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        );
    }

    /// The next message, or `None` when nothing came within `wait`.
    pub fn recv(&self, wait: Duration) -> Option<Incoming> {
        match self.rx.recv_timeout(wait) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Incoming::Closed),
        }
    }

    pub fn stderr_text(&self) -> String {
        self.stderr
            .lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }
}

/// Signals an agent's whole process group.
fn signal(pid: u32, sig: &str) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args([&format!("-{sig}"), "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = (pid, sig);
}

/// JSON-RPC error codes.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_PARAMS: i64 = -32602;
pub(crate) const INTERNAL_ERROR: i64 = -32603;
/// ACP's "resource not found" (a file that isn't there).
pub(crate) const NOT_FOUND: i64 = -32002;
