// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Carriers: programs that carry sealed messages to other servers over some
//! network, such as Reticulum. Each is a program of its own in a folder of its
//! own, with a `carrier.json` that describes it. It is started here, given
//! sealed messages in lines of JSON, and started again when it ends. The
//! interface is in `integrations/carriers/README.md`.
//!
//! Carriers are looked for in the `carriers` folder beside the server's own
//! program, or where `BLASTFURNACE_CARRIERS` says; never where a setting says,
//! because a setting that names a program to run would let an admin run
//! anything.

use super::*;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// The version of the interface this server speaks.
pub const INTERFACE: u64 = 1;
/// The longest line read: the largest message in base64, and a little.
const MAX_LINE: usize = MAX_MESSAGE / 3 * 4 + 4096;
/// The most a carrier may ask to be kept for it.
const MAX_KEEP: usize = 16 * 1024;
/// A carrier must take messages of this size: a hello, and a little.
const MIN_MESSAGE: usize = 8 * 1024;
/// The longest usual delay of a network: a server waits for an answer.
const MAX_DELAY: u64 = 600;

type Done = oneshot::Sender<Result<(), String>>;

/// What a carrier says of its network. It decides what is sent over it, and
/// how long to wait.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// The largest message in bytes.
    pub max: usize,
    /// Its usual speed; 0 when it isn't known, or fast.
    pub bits_per_second: u64,
    /// How long a small message usually takes to arrive.
    pub delay_seconds: u64,
    pub cost: Cost,
    pub direction: Direction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cost {
    Free,
    /// By use: only what matters goes over it, and only when nothing free does.
    Paid,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Both,
    /// This server can only send over it. Answers need another carrier.
    Send,
    /// This server can only receive over it.
    Receive,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max: MAX_MESSAGE,
            bits_per_second: 0,
            delay_seconds: 0,
            cost: Cost::Free,
            direction: Direction::Both,
        }
    }
}

impl Limits {
    /// From a `ready` or `limits` line. What it doesn't say is as usual.
    fn from_line(v: &Value) -> Result<Limits> {
        let v = &v["limits"];
        ensure!(
            v.is_null() || v.is_object(),
            "the carrier's limits aren't an object"
        );
        let mut l: Limits = match v {
            Value::Null => Limits::default(),
            v => serde_json::from_value(v.clone())
                .context("the carrier's limits aren't ones this server knows")?,
        };
        l.max = l.max.min(MAX_MESSAGE);
        ensure!(
            l.max >= MIN_MESSAGE,
            "the carrier takes messages of at most {} bytes; a server needs {MIN_MESSAGE}",
            l.max
        );
        ensure!(
            l.delay_seconds <= MAX_DELAY,
            "the carrier's network takes {} seconds a message; a server can wait {MAX_DELAY}",
            l.delay_seconds
        );
        Ok(l)
    }

    /// Whether to send less, and ask less often.
    pub fn slow(&self) -> bool {
        self.cost == Cost::Paid
            || self.delay_seconds >= 5
            || (1..20_000).contains(&self.bits_per_second)
    }

    pub fn sends(&self) -> bool {
        self.direction != Direction::Receive
    }

    pub fn receives(&self) -> bool {
        self.direction != Direction::Send
    }

    /// How long a message of `len` bytes may take to arrive, at most.
    pub fn takes(&self, len: usize) -> Duration {
        let sending = match self.bits_per_second {
            0 => 0,
            n => len as u64 * 8 / n,
        };
        Duration::from_secs((2 * self.delay_seconds + 3 * sending).min(1800))
    }

    /// Smaller is better: free before paid, then the quicker.
    fn rank(&self) -> (Cost, u64, u64) {
        let speed = match self.bits_per_second {
            0 => u64::MAX,
            n => n,
        };
        (self.cost, self.delay_seconds, u64::MAX - speed)
    }
}

/// A carrier, and a server's address on its network.
pub type Way = (String, String);

/// The carriers a message of `len` bytes can take to a server, best first,
/// and its address on each.
pub fn ways(running: &HashMap<String, Limits>, card: &Card, len: usize) -> Vec<Way> {
    let mut out: Vec<_> = card
        .addresses
        .iter()
        .filter_map(|(name, address)| {
            let l = running.get(name)?;
            (l.sends() && len <= l.max).then_some((l.rank(), name, address))
        })
        .collect();
    out.sort();
    out.into_iter()
        .map(|(_, n, a)| (n.clone(), a.clone()))
        .collect()
}

/// A carrier that runs.
pub struct Running {
    lines: mpsc::UnboundedSender<String>,
    sending: HashMap<u64, Done>,
    next: u64,
    /// This server's address on its network; empty when it only sends.
    pub address: String,
    pub library: String,
    pub limits: Limits,
}

impl Running {
    pub fn send(
        &mut self,
        to: &str,
        sealed: &[u8],
    ) -> Result<oneshot::Receiver<Result<(), String>>> {
        self.sending.retain(|_, d| !d.is_closed());
        ensure!(self.sending.len() < 256, "offline: the carrier is busy");
        let id = self.next;
        self.next += 1;
        let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sealed);
        let line = json!({"do": "send", "id": id, "to": to, "data": data});
        self.lines
            .send(format!("{line}\n"))
            .map_err(|_| anyhow!("offline: the carrier isn't running"))?;
        let (tx, rx) = oneshot::channel();
        self.sending.insert(id, tx);
        Ok(rx)
    }
}

/// `carrier.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    /// The network's name, and the folder's: two carriers of one name can
    /// talk to each other.
    pub carrier: String,
    pub title: String,
    #[serde(default)]
    pub about: String,
    /// The version of the interface it speaks.
    pub interface: u64,
    /// The program, in the same folder.
    run: String,
    /// The program is a Python script.
    #[serde(default)]
    python: Option<Python>,
    /// Options that are never shown again once set.
    #[serde(default)]
    pub secret_options: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Python {
    /// Commands that are installed with what the script needs: it runs with
    /// their Python, also when pipx gave them a place of their own.
    #[serde(default)]
    beside: Vec<String>,
}

/// The folders carriers are in.
fn folders() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("BLASTFURNACE_CARRIERS").filter(|p| !p.is_empty()) {
        return std::env::split_paths(&p)
            .filter(|p| p.is_absolute())
            .collect();
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let Some(dir) = exe.parent().filter(|d| d.is_absolute()) else {
        return vec![];
    };
    vec![
        dir.join("carriers"),
        dir.join("../share/blastfurnace/carriers"),
    ]
}

pub fn valid_name(n: &str) -> bool {
    blastfurnace_proto::mesh::valid_carrier(n)
}

/// A carrier's folder and description, if it is installed.
pub fn manifest(name: &str) -> Result<Option<(PathBuf, Manifest)>> {
    if !valid_name(name) {
        return Ok(None);
    }
    for f in folders() {
        let dir = f.join(name);
        let file = dir.join("carrier.json");
        if !file.is_file() {
            continue;
        }
        let size = std::fs::metadata(&file)?.len();
        ensure!(size <= 64 * 1024, "carrier.json is too large");
        let m: Manifest = serde_json::from_slice(&std::fs::read(&file)?)
            .map_err(|e| anyhow!("carrier.json: {e}"))?;
        ensure!(
            m.carrier == name,
            "carrier.json is for {:?}, but its folder is {name}",
            m.carrier
        );
        return Ok(Some((dir, m)));
    }
    Ok(None)
}

/// The names of the carriers installed.
pub fn installed() -> Vec<String> {
    let mut out = vec![];
    for f in folders() {
        for e in std::fs::read_dir(f).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if valid_name(&n) && e.path().join("carrier.json").is_file() && out.len() < 32 {
                out.push(n);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// What was found out about a carrier and what it needs.
#[derive(Debug, Clone, Serialize)]
pub struct Found {
    /// `ready`; `missing`, `old` or `new` (than is known to work) of what
    /// it needs; `no_python`; `not_installed` or `broken` of the carrier.
    pub state: &'static str,
    /// The version of what it needs.
    pub version: Option<String>,
    /// For the admin: what is wrong, and what to do.
    pub message: Option<String>,
    #[serde(skip)]
    run: Option<Run>,
}

#[derive(Debug, Clone)]
enum Run {
    /// A program, and what comes before our own arguments.
    Program(PathBuf, Vec<PathBuf>),
    /// Tests stand in for the program on a local port.
    #[cfg(debug_assertions)]
    Port(String),
}

impl Found {
    fn not(state: &'static str, message: impl Into<String>) -> Found {
        Found {
            state,
            version: None,
            message: Some(message.into()),
            run: None,
        }
    }

    pub fn ready(&self) -> bool {
        self.run.is_some()
    }
}

/// The Python an installed command runs with.
fn python_of(script: &str) -> Option<PathBuf> {
    let mut lines = script.lines();
    let first = lines.next()?.strip_prefix("#!")?.trim();
    let p = if first == "/bin/sh" {
        // How pip writes a path that is long or has spaces.
        let l = lines.next()?.strip_prefix("'''exec' ")?;
        match l.strip_prefix('"') {
            Some(l) => l.split('"').next()?,
            None => l.split(' ').next()?,
        }
    } else {
        first.split(' ').next()?
    };
    let p = PathBuf::from(p);
    let python = p.file_name()?.to_str()?.starts_with("python");
    (p.is_absolute() && python).then_some(p)
}

/// The Pythons that may have what a carrier needs, likeliest first.
fn pythons(beside: &[String]) -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("BLASTFURNACE_PYTHON").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return if p.is_absolute() { vec![p] } else { vec![] };
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    // A server started by the system has a short PATH.
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(h).join(".local/bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    dirs.retain(|d| d.is_absolute());
    let mut out: Vec<PathBuf> = vec![];
    for d in &dirs {
        for c in beside.iter().filter(|c| valid_name(c)) {
            if cfg!(windows) {
                if d.join(format!("{c}.exe")).is_file() {
                    out.extend([d.join("python.exe"), d.join("../python.exe")]);
                }
            } else if let Ok(f) = std::fs::File::open(d.join(c)) {
                let mut head = vec![];
                let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, 2048), &mut head);
                out.extend(python_of(&String::from_utf8_lossy(&head)));
            }
        }
    }
    for d in &dirs {
        // Without Apple's developer tools this one only offers to install them.
        if cfg!(target_os = "macos")
            && d.as_path() == Path::new("/usr/bin")
            && !Path::new("/Library/Developer/CommandLineTools/usr/bin/python3").exists()
        {
            continue;
        }
        out.push(d.join(if cfg!(windows) {
            "python.exe"
        } else {
            "python3"
        }));
    }
    let mut seen = HashSet::new();
    out.retain(|p| p.is_file() && seen.insert(p.clone()));
    out.truncate(12);
    out
}

/// A command that gets nothing of ours but what Python needs to find what
/// is installed for this user.
fn command(program: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(program);
    c.env_clear().kill_on_drop(true);
    for k in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "SystemRoot",
        "TMPDIR",
        "TEMP",
    ] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    c
}

/// Ask a carrier whether it has what it needs, with `--check`.
async fn check(p: PathBuf, args: Vec<PathBuf>) -> Option<Found> {
    let out = command(&p)
        .args(&args)
        .arg("--check")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(10), out)
        .await
        .ok()?
        .ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    if v["is"] != "check" {
        return None;
    }
    let state = match v["state"].as_str() {
        Some("ready") => "ready",
        Some("old") => "old",
        Some("new") => "new",
        _ => "missing",
    };
    let text = |k: &str| {
        v[k].as_str()
            .map(|s| s.chars().take(300).collect::<String>())
    };
    Some(Found {
        state,
        version: text("version"),
        message: text("why"),
        run: (state == "ready").then_some(Run::Program(p, args)),
    })
}

/// Look for a carrier and what it needs.
async fn look(name: &str) -> Found {
    let (dir, m) = match manifest(name) {
        Ok(Some(x)) => x,
        Ok(None) => {
            return Found::not(
                "not_installed",
                format!(
                    "there is no carriers/{name} folder beside the server; \
                     BLASTFURNACE_CARRIERS can name another place for carriers"
                ),
            )
        }
        Err(e) => return Found::not("broken", e.to_string()),
    };
    if m.interface != INTERFACE {
        return Found::not(
            "broken",
            format!(
                "it speaks version {} of the carrier interface, and this server version {INTERFACE}",
                m.interface
            ),
        );
    }
    #[cfg(debug_assertions)]
    if let Some(a) = m.run.strip_prefix("tcp:127.0.0.1:") {
        return Found {
            state: "ready",
            version: None,
            message: None,
            run: Some(Run::Port(format!("127.0.0.1:{a}"))),
        };
    }
    let program = dir.join(&m.run);
    if Path::new(&m.run).file_name() != Some(m.run.as_ref()) || !program.is_file() {
        return Found::not("broken", format!("its program {:?} isn't there", m.run));
    }
    let Some(python) = &m.python else {
        return check(program, vec![])
            .await
            .unwrap_or_else(|| Found::not("broken", "its program doesn't answer --check"));
    };
    let mut best = Found::not(
        "no_python",
        format!("Python 3.8 or later isn't installed; {} needs it", m.title),
    );
    for p in pythons(&python.beside) {
        let Some(found) = check(p, vec![program.clone()]).await else {
            continue;
        };
        if found.ready() {
            return found;
        }
        // The wrong version says more than none at all.
        if best.version.is_none() {
            best = found;
        }
    }
    best
}

/// The carriers installed, and those turned on.
pub fn known(s: &Store) -> Vec<String> {
    let mut out = installed();
    out.extend(settings(s).carriers.into_keys());
    out.sort();
    out.dedup();
    out
}

/// Look again, for a person who asks how it stands.
pub async fn refresh(srv: &Shared) {
    let names = srv.with_store(|s| Ok(known(s))).unwrap_or_default();
    let mut looks = tokio::task::JoinSet::new();
    for n in names {
        let fresh = srv
            .mesh
            .live()
            .found
            .get(&n)
            .is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(5));
        if !fresh {
            looks.spawn(async move { (look(&n).await, n) });
        }
    }
    let mut again = false;
    while let Some(r) = looks.join_next().await {
        let Ok((f, n)) = r else { continue };
        let ready = f.ready();
        let mut l = srv.mesh.live();
        let was = l.found.insert(n.clone(), (Instant::now(), f));
        // Installed since the last try: don't wait for the next.
        again |= ready && was.is_some_and(|(_, f)| !f.ready()) && !l.running.contains_key(&n);
    }
    if again {
        srv.mesh.found.send_replace(());
    }
}

/// Run each carrier that is turned on, whatever happens to the others.
pub async fn keep_running(srv: Shared) {
    let mut changed = srv.mesh.changed.subscribe();
    let mut kept = HashSet::new();
    note_running(&srv);
    loop {
        changed.borrow_and_update();
        let on = srv.with_store(|s| Ok(settings(s))).unwrap_or_default();
        for (n, _) in on.carriers.into_iter().filter(|(_, c)| c.enabled) {
            if kept.insert(n.clone()) {
                tokio::spawn(keep_one(srv.clone(), n));
            }
        }
        if changed.changed().await.is_err() {
            return;
        }
    }
}

/// The options a carrier should run with now, if it should run.
fn wanted(srv: &Shared, name: &str) -> Option<Value> {
    srv.with_store(|s| {
        let c = settings(s).carriers.remove(name);
        let on = c.filter(|c| c.enabled && fed::settings(s).enabled);
        Ok(on.map(|c| Value::Object(c.options)))
    })
    .ok()?
}

/// Run one carrier while it is turned on; wait longer each time it fails.
async fn keep_one(srv: Shared, name: String) {
    let mut changed = srv.mesh.changed.subscribe();
    let mut found = srv.mesh.found.subscribe();
    let mut wait = 2;
    loop {
        changed.borrow_and_update();
        found.borrow_and_update();
        let Some(options) = wanted(&srv, &name) else {
            srv.mesh.live().errors.remove(&name);
            // Federation may be turned on without a word to us.
            let _ = tokio::time::timeout(Duration::from_secs(30), changed.changed()).await;
            continue;
        };
        let began = Instant::now();
        let out = {
            let run = run(&srv, &name, &options);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    r = &mut run => break r,
                    // Stopped by dropping it; started with the new options.
                    _ = changed.changed() => {
                        if wanted(&srv, &name).as_ref() != Some(&options) {
                            break Ok(());
                        }
                    }
                }
            }
        };
        let missing = {
            let mut l = srv.mesh.live();
            l.running.remove(&name);
            match &out {
                Ok(()) => l.errors.remove(&name),
                Err(e) => l.errors.insert(name.clone(), e.to_string()),
            };
            l.found.get(&name).is_some_and(|(_, f)| !f.ready())
        };
        note_running(&srv);
        if out.is_ok() || began.elapsed() > Duration::from_secs(600) {
            wait = 2;
        }
        if out.is_ok() {
            continue;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
            _ = changed.changed() => {}
            _ = found.changed(), if missing => {}
        }
        wait = (wait * 2).min(300);
    }
}

/// Write down which carriers run, for [`batch_for`].
pub fn note_running(srv: &Server) {
    let v: HashMap<String, Limits> = srv.mesh.live().limits();
    let _ = srv.with_store(|s| s.meta_set("mesh_running", &serde_json::to_string(&v)?));
}

async fn run(srv: &Shared, name: &str, options: &Value) -> Result<()> {
    let found = look(name).await;
    srv.mesh
        .live()
        .found
        .insert(name.to_string(), (Instant::now(), found.clone()));
    let Some(how) = found.run else {
        bail!("{}", found.message.unwrap_or_default());
    };
    let keep = srv.with_store(|s| s.meta_get(&format!("mesh_keep:{name}")))?;
    let start = json!({"do": "start", "v": INTERFACE, "keep": keep.unwrap_or_default(),
        "dir": srv.mesh.dir(srv.config.data_dir.as_deref()).join(name),
        "options": options, "max": MAX_MESSAGE});
    match how {
        Run::Program(p, args) => {
            let mut c = command(&p);
            c.args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = c
                .spawn()
                .map_err(|e| anyhow!("the carrier didn't start: {e}"))?;
            let (i, o, e) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
            let (Some(i), Some(o), Some(e)) = (i, o, e) else {
                bail!("the carrier didn't start");
            };
            let said = Arc::new(Mutex::new(String::new()));
            let s2 = said.clone();
            let tag = name.to_string();
            tokio::spawn(async move {
                let mut e = BufReader::new(e);
                while let Ok(Some(l)) = line(&mut e, 4096).await {
                    crate::admin::log("info", format!("carrier {tag}: {l}"));
                    if let Ok(mut s) = s2.lock() {
                        *s = l;
                    }
                }
            });
            let r = talk(srv, name, start, i, o).await;
            if matches!(&r, Err(e) if e.is::<Refused>()) {
                return r;
            }
            // Let its last words arrive.
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            let said = said.lock().map(|s| s.clone()).unwrap_or_default();
            match r {
                Err(e) if !said.is_empty() => Err(anyhow!("{e} ({said})")),
                r => r,
            }
        }
        #[cfg(debug_assertions)]
        Run::Port(a) => {
            let (r, w) = tokio::net::TcpStream::connect(a).await?.into_split();
            talk(srv, name, start, w, r).await
        }
    }
}

/// A line of at most `max` bytes, without its end.
async fn line(
    r: &mut (impl tokio::io::AsyncBufRead + Unpin),
    max: usize,
) -> Result<Option<String>> {
    let mut buf = vec![];
    loop {
        let b = r.fill_buf().await?;
        if b.is_empty() {
            return Ok(None);
        }
        let end = b.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(b.len());
        ensure!(buf.len() + n <= max, "the carrier sent too long a line");
        buf.extend_from_slice(&b[..n]);
        r.consume(end.map_or(n, |n| n + 1));
        if end.is_some() {
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
    }
}

/// The carrier said why it can't start.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Keep what a carrier needs again at its next start, such as its key, in
/// the encrypted database.
fn keep_for(srv: &Shared, name: &str, line: &Value) -> Result<()> {
    let Some(k) = line["keep"].as_str() else {
        return Ok(());
    };
    ensure!(k.len() <= MAX_KEEP, "the carrier wants too much kept");
    srv.with_store(|s| s.meta_set(&format!("mesh_keep:{name}"), k))
}

async fn talk(
    srv: &Shared,
    name: &str,
    start: Value,
    mut to: impl AsyncWrite + Unpin,
    from: impl AsyncRead + Unpin,
) -> Result<()> {
    let mut from = BufReader::new(from);
    to.write_all(format!("{start}\n").as_bytes()).await?;
    to.flush().await?;
    let first = tokio::time::timeout(Duration::from_secs(60), line(&mut from, MAX_LINE))
        .await
        .map_err(|_| anyhow!("the carrier doesn't answer"))??
        .context("the carrier ended")?;
    let ready: Value = serde_json::from_str(&first).unwrap_or_default();
    if ready["is"] == "no" {
        let why = ready["why"].as_str().unwrap_or("the carrier can't start");
        return Err(Refused(why.chars().take(500).collect()).into());
    }
    ensure!(
        ready["is"] == "ready" && ready["v"] == INTERFACE,
        "the carrier isn't one this server can use"
    );
    let limits = Limits::from_line(&ready)?;
    let address = ready["address"].as_str().unwrap_or("").to_string();
    ensure!(
        !limits.receives() || blastfurnace_proto::mesh::valid_address(&address),
        "the carrier gave no address"
    );
    // Its key, so that this server's address stays the same.
    keep_for(srv, name, &ready)?;
    let (tx, mut lines) = mpsc::unbounded_channel::<String>();
    {
        let mut l = srv.mesh.live();
        if limits.receives() {
            l.addresses.insert(name.to_string(), address.clone());
        } else {
            l.addresses.remove(name);
        }
        l.running.insert(
            name.to_string(),
            Running {
                lines: tx,
                sending: HashMap::new(),
                next: 1,
                address: if limits.receives() {
                    address
                } else {
                    String::new()
                },
                library: ready["lib"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(100)
                    .collect(),
                limits,
            },
        );
        l.errors.remove(name);
        l.backoff.clear();
        l.since = Some(Instant::now());
    }
    note_running(srv);
    let write = async {
        while let Some(l) = lines.recv().await {
            to.write_all(l.as_bytes()).await?;
            to.flush().await?;
        }
        Ok(())
    };
    let read = async {
        while let Some(l) = line(&mut from, MAX_LINE).await? {
            let Ok(v) = serde_json::from_str::<Value>(&l) else {
                continue;
            };
            let id = v["id"].as_u64().unwrap_or(0);
            let done = |r| {
                let d = srv.mesh.live().running.get_mut(name)?.sending.remove(&id)?;
                d.send(r).ok()
            };
            match v["is"].as_str() {
                Some("got") => {
                    let data = v["data"].as_str().unwrap_or("");
                    let e = &base64::engine::general_purpose::STANDARD;
                    if let Ok(b) = base64::Engine::decode(e, data) {
                        arrived(srv, name, b);
                    }
                }
                Some("sent") => {
                    done(Ok(()));
                }
                Some("failed") => {
                    let why = v["why"].as_str().unwrap_or("not delivered");
                    done(Err(why.chars().take(200).collect()));
                }
                Some("keep") => keep_for(srv, name, &v)?,
                Some("limits") => {
                    let new = Limits::from_line(&v)?;
                    if let Some(r) = srv.mesh.live().running.get_mut(name) {
                        // Where this server is doesn't change while it runs.
                        ensure!(
                            r.limits.receives() == new.receives(),
                            "the carrier can't change whether it receives while it runs"
                        );
                        r.limits = new;
                    }
                    note_running(srv);
                }
                _ => {}
            }
        }
        bail!("the carrier ended")
    };
    tokio::select! {
        r = write => r,
        r = read => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(v: Value) -> Result<Limits> {
        Limits::from_line(&json!({ "limits": v }))
    }

    #[test]
    fn limits_a_carrier_states() {
        let l = limits(Value::Null).unwrap();
        assert_eq!(l, Limits::default());
        assert!(!l.slow() && l.sends() && l.receives());
        assert_eq!(limits(json!({"max": 1u64 << 40})).unwrap().max, MAX_MESSAGE);
        for slow in [
            json!({"bits_per_second": 1200}),
            json!({"delay_seconds": 40}),
            json!({"cost": "paid", "later": "ignored"}),
        ] {
            assert!(limits(slow).unwrap().slow());
        }
        for bad in [
            json!({"max": 340}),
            json!({"delay_seconds": 7200}),
            json!({"cost": "cheap"}),
            json!({"direction": "up"}),
            json!([]),
        ] {
            assert!(limits(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_best_way_comes_first() {
        let mut card: Card = serde_json::from_value(json!({"v": 1, "domain": "a.test",
            "url": "https://a.test", "key": "", "relay_key": "", "at": 0,
            "addresses": {"lora": "1", "sat": "2", "lan": "3", "down": "4", "off": "5"}}))
        .unwrap();
        let running: HashMap<String, Limits> = [
            ("sat", json!({"cost": "paid"})),
            ("lora", json!({"bits_per_second": 1200, "max": 32768})),
            ("lan", json!({})),
            ("down", json!({"direction": "receive"})),
        ]
        .map(|(n, v)| (n.to_string(), limits(v).unwrap()))
        .into();
        let names = |c: &Card, len| {
            ways(&running, c, len)
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&card, 100), ["lan", "lora", "sat"]);
        assert_eq!(names(&card, 40_000), ["lan", "sat"]);
        card.addresses.remove("lan");
        assert_eq!(names(&card, 40_000), ["sat"]);
        card.addresses.clear();
        assert!(names(&card, 1).is_empty());
    }

    #[test]
    fn the_python_of_a_script() {
        for (s, p) in [
            ("#!/usr/bin/python3\nx", Some("/usr/bin/python3")),
            ("#!/v/bin/python3.12 -sE\nx", Some("/v/bin/python3.12")),
            (
                "#!/bin/sh\n'''exec' \"/a long/bin/python\" \"$0\" \"$@\"\n' '''",
                Some("/a long/bin/python"),
            ),
            (
                "#!/bin/sh\n'''exec' /v/bin/python3 \"$0\"",
                Some("/v/bin/python3"),
            ),
            ("#!/usr/bin/env python3\n", None),
            ("#!python3\n", None),
            ("#!/bin/sh\necho", None),
            ("\u{7f}ELF", None),
            ("", None),
        ] {
            assert_eq!(python_of(s), p.map(PathBuf::from), "{s}");
        }
    }
}
