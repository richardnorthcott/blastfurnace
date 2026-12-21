// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sandboxes for agent runs (feature `sandboxes`): a machine of its own for
//! one run, thrown away at the end.
//!
//! [`Provider`] is what a place that makes sandboxes can do. Two are built:
//! [`container`] (Docker or Apple's `container`, on a node; [`local`] drives
//! it from the worker) and Boat (in the server, which holds its key). To
//! add another cloud provider, implement the trait in the server's
//! `sandboxes` folder and name it in `sandboxes::provider`.
//!
//! [`job`] is the same for all of them: it puts the code, the skills and
//! the prompt in, starts the agent, and takes the work out again. Nothing
//! that comes out is trusted: paths are checked, sizes are capped, and
//! nothing is run outside.

pub(crate) mod actions;
pub mod container;
pub mod job;
pub mod local;

use anyhow::Result;

/// A size of machine, with its price.
#[derive(Debug, Clone, PartialEq)]
pub struct Size {
    pub id: String,
    pub label: String,
    pub cpus: f64,
    pub memory_gb: f64,
    /// Millionths of a US dollar an hour. `None`: not known. 0: free.
    pub micros_per_hour: Option<i64>,
}

/// What to make.
#[derive(Debug, Clone, Default)]
pub struct Spec {
    /// Our id for it (`sb_…`). The provider keeps it beside the sandbox, so
    /// one whose making we lost track of is found again.
    pub tag: String,
    pub size: String,
    pub cpus: f64,
    pub memory_gb: f64,
    /// No network at all.
    pub offline: bool,
    /// The provider stops it by itself after this long, whatever we do.
    pub lifetime_s: u64,
}

/// Why a sandbox wasn't made.
#[derive(Debug)]
pub enum CreateError {
    /// The provider said no: there is none.
    Refused(anyhow::Error),
    /// There may be one (a timeout, a lost connection): look for the tag
    /// before trying again.
    Unsure(anyhow::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Ready,
    /// Stopped by the provider, or broken.
    Stopped(String),
    /// The provider has no such sandbox.
    Missing,
}

/// A command to run inside.
#[derive(Debug, Clone, Default)]
pub struct Cmd {
    /// For `sh -c`. Never holds a secret.
    pub script: String,
    /// Secrets go here: a provider passes them apart from the command.
    pub env: Vec<(String, String)>,
    pub stdin: Vec<u8>,
    pub timeout_s: u64,
}

impl Cmd {
    pub fn new(script: impl Into<String>) -> Self {
        Self {
            script: script.into(),
            timeout_s: 60,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// How a deletion went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deleted {
    /// The provider confirmed that it's gone.
    Confirmed,
    /// Under way: ask again with this.
    Pending(String),
}

/// Somewhere that makes sandboxes.
pub trait Provider: Send + Sync {
    /// `local`, `boat`, …
    fn kind(&self) -> &'static str;
    /// What sizes there are, and what they cost.
    fn sizes(&self) -> Vec<Size>;
    /// The folder the agent lives in.
    fn home(&self) -> String;
    /// Makes one. Never called twice for a tag without [`Provider::find`].
    fn create(&self, spec: &Spec) -> std::result::Result<String, CreateError>;
    /// The sandbox with this tag, if there is one.
    fn find(&self, tag: &str) -> Result<Option<String>>;
    /// Every sandbox this server or node made, as (id, tag).
    fn list(&self) -> Result<Vec<(String, String)>>;
    fn status(&self, id: &str) -> Result<Status>;
    /// Runs a command and waits for it.
    fn run(&self, id: &str, cmd: &Cmd) -> Result<Output>;
    /// Starts a command and answers a handle for [`Provider::poll`].
    fn start(&self, id: &str, cmd: &Cmd) -> Result<String>;
    /// The command's exit code once it ended.
    fn poll(&self, id: &str, handle: &str) -> Result<Option<i32>>;
    /// Ends a command started with [`Provider::start`].
    fn kill(&self, id: &str, handle: &str) -> Result<()>;
    /// Writes a file of at most [`MAX_PIECE`] bytes.
    fn put(&self, id: &str, path: &str, bytes: &[u8]) -> Result<()>;
    /// Reads a file; `None` when it is larger than `max`.
    fn get(&self, id: &str, path: &str, max: usize) -> Result<Option<Vec<u8>>>;
    /// Moves the provider's own stop to this long from now.
    fn extend(&self, id: &str, lifetime_s: u64) -> Result<()>;
    /// Stops it, keeping what's on it. [`Provider::delete`] doesn't need it.
    fn stop(&self, id: &str) -> Result<()>;
    /// Deletes it. `pending` is what an earlier call answered.
    fn delete(&self, id: &str, pending: Option<&str>) -> Result<Deleted>;
    /// What it cost, in millionths of a US dollar, once the provider says.
    fn charge(&self, id: &str) -> Result<Option<i64>>;
}

/// The largest file [`Provider::put`] and [`Provider::get`] move.
pub const MAX_PIECE: usize = 4 * 1024 * 1024;
