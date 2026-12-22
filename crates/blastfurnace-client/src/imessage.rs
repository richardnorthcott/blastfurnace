// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Your own iMessage conversations in Blastfurnace, through your Mac.
//!
//! ```text
//! blastfurnace imessage                       # keep going, every few seconds
//! blastfurnace imessage once=true             # one pass, then stop
//! blastfurnace imessage since_days=7 chats=+819012345678,kim@example.com
//! ```
//!
//! Runs on the Mac where Messages is signed in, as the person whose
//! messages they are. It reads `~/Library/Messages/chat.db` (the folder
//! needs Full Disk Access for the program that runs it: Terminal, or the
//! helper app) and keeps one private space, "iMessage", that only its owner
//! is in. Each conversation is a post; each message a comment on it, its
//! words quoted so nothing in them calls anyone. What the owner writes on
//! one of those posts in any Blastfurnace app is sent to that conversation
//! with Messages. Pictures and files come along both ways.
//!
//! What it never does: start a conversation (it answers only chats that
//! are already in Messages), send to anyone else, send more than
//! [`MAX_SENDS_PER_MINUTE`] a minute, or share the space. It is for a
//! person's own conversations, not for messaging customers: that is Apple
//! Messages for Business, through an approved provider.
//!
//! State (which chat is which post, what was copied and sent) is kept in
//! `imessage.json` in the Blastfurnace folder.

use crate::Client;
use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The most messages sent to Messages in one minute.
pub const MAX_SENDS_PER_MINUTE: usize = 20;
/// Seconds from 1970 to 2001, where Messages counts from.
const APPLE_EPOCH: i64 = 978_307_200;
/// The longest a copied message's words may be.
const MAX_WORDS: usize = 20_000;

/// One message as Messages keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub rowid: i64,
    pub chat: String,
    pub chat_name: String,
    pub from_me: bool,
    pub sender: String,
    pub text: String,
    /// Milliseconds since 1970.
    pub at: i64,
    /// Paths of attached files on this Mac.
    pub files: Vec<PathBuf>,
}

/// What is sent to Messages: the words, or one file, to a chat it has.
pub trait Sender {
    fn send_text(&mut self, chat: &str, text: &str) -> Result<()>;
    fn send_file(&mut self, chat: &str, file: &Path) -> Result<()>;
}

/// Sends with the Messages app, through AppleScript. The words and the
/// chat are passed as arguments, never put into the script.
pub struct MessagesApp;

impl Sender for MessagesApp {
    fn send_text(&mut self, chat: &str, text: &str) -> Result<()> {
        osascript(
            "on run argv\ntell application \"Messages\" to send (item 1 of argv) to chat id (item 2 of argv)\nend run",
            &[text, chat],
        )
    }
    fn send_file(&mut self, chat: &str, file: &Path) -> Result<()> {
        let p = file.to_string_lossy();
        osascript(
            "on run argv\ntell application \"Messages\" to send (POSIX file (item 1 of argv)) to chat id (item 2 of argv)\nend run",
            &[&p, chat],
        )
    }
}

fn osascript(script: &str, args: &[&str]) -> Result<()> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .args(args)
        .output()
        .context("can't run osascript; this needs a Mac")?;
    if !out.status.success() {
        bail!(
            "Messages refused: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Where Messages keeps its database.
pub fn default_db() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Messages/chat.db")
}

/// Opens Messages' database to read only.
pub fn open_db(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .and_then(|c| {
        c.query_row("SELECT count(*) FROM message LIMIT 1", [], |r| r.get::<_, i64>(0))?;
        Ok(c)
    })
    .with_context(|| {
        format!(
            "can't read {}: give Full Disk Access to the app that runs this (System Settings ▸ Privacy & Security ▸ Full Disk Access)",
            path.display()
        )
    })
}

/// The words of a message: `text`, or, on newer macOS where that is often
/// empty, the string inside `attributedBody` (an archived
/// NSAttributedString).
pub fn words(text: Option<String>, body: Option<Vec<u8>>) -> String {
    if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
        return t;
    }
    body.as_deref()
        .and_then(archived_string)
        .unwrap_or_default()
}

/// The first NSString in a typedstream archive.
fn archived_string(b: &[u8]) -> Option<String> {
    let at = b.windows(8).position(|w| w == b"NSString")? + 8;
    // A few bytes of class data, then `+` and the length.
    let plus = b[at..].iter().take(16).position(|&x| x == b'+')? + at + 1;
    let (len, start) = match *b.get(plus)? {
        0x81 => (
            u16::from_le_bytes([*b.get(plus + 1)?, *b.get(plus + 2)?]) as usize,
            plus + 3,
        ),
        0x82 => (
            u32::from_le_bytes([
                *b.get(plus + 1)?,
                *b.get(plus + 2)?,
                *b.get(plus + 3)?,
                *b.get(plus + 4)?,
            ]) as usize,
            plus + 5,
        ),
        n => (n as usize, plus + 1),
    };
    let s = b.get(start..start.checked_add(len)?)?;
    String::from_utf8(s.to_vec()).ok()
}

/// Messages after `after` (a ROWID), oldest first, at most `limit`.
/// Reactions ("Loved …") and other bookkeeping rows are left out.
pub fn read_since(
    db: &Connection,
    after: i64,
    since_ms: i64,
    limit: usize,
) -> Result<Vec<Message>> {
    let apple_ns = (since_ms / 1000 - APPLE_EPOCH).max(0) * 1_000_000_000;
    let mut q = db.prepare(
        "SELECT m.ROWID, c.guid, COALESCE(c.display_name, ''), c.chat_identifier,
                m.is_from_me, COALESCE(h.id, ''), m.text, m.attributedBody, m.date
         FROM message m
         JOIN chat_message_join cm ON cm.message_id = m.ROWID
         JOIN chat c ON c.ROWID = cm.chat_id
         LEFT JOIN handle h ON h.ROWID = m.handle_id
         WHERE m.ROWID > ?1 AND m.date >= ?2
           AND COALESCE(m.associated_message_type, 0) = 0
           AND COALESCE(m.item_type, 0) = 0
         ORDER BY m.ROWID LIMIT ?3",
    )?;
    let rows = q.query_map(rusqlite::params![after, apple_ns, limit as i64], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)? != 0,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<Vec<u8>>>(7)?,
            r.get::<_, i64>(8)?,
        ))
    })?;
    let mut out = vec![];
    for row in rows {
        let (rowid, chat, display, ident, from_me, sender, text, body, date) = row?;
        let secs = if date > 1_000_000_000_000 {
            date / 1_000_000_000
        } else {
            date
        };
        let mut files = vec![];
        let mut fq = db.prepare(
            "SELECT a.filename FROM attachment a
             JOIN message_attachment_join ma ON ma.attachment_id = a.ROWID
             WHERE ma.message_id = ?1",
        )?;
        for f in fq.query_map([rowid], |r| r.get::<_, Option<String>>(0))? {
            if let Some(f) = f? {
                files.push(expand_home(&f));
            }
        }
        let mut text = words(text, body);
        // Messages puts U+FFFC where an attachment sits.
        text = text.replace('\u{fffc}', "").trim().to_string();
        if text.is_empty() && files.is_empty() {
            continue;
        }
        out.push(Message {
            rowid,
            chat,
            chat_name: if display.is_empty() {
                ident.unwrap_or_default()
            } else {
                display
            },
            from_me,
            sender,
            text,
            at: (secs + APPLE_EPOCH) * 1000,
            files,
        });
    }
    Ok(out)
}

fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(p),
    }
}

/// What the bridge remembers between runs.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub space: Option<String>,
    /// The last message copied (Messages' ROWID).
    pub last_row: i64,
    /// Chat guid → post id.
    pub posts: BTreeMap<String, String>,
    /// Comments this bridge wrote (copies of messages): never sent back.
    pub written: BTreeSet<String>,
    /// Comments of the owner that were sent, or are being.
    pub sent: BTreeSet<String>,
    /// Words just sent, so the copy Messages keeps of them isn't copied
    /// back: (chat, words).
    #[serde(default)]
    pub echo: Vec<(String, String)>,
    /// When it started, ms: older comments of the owner are never sent.
    pub started_at: i64,
}

impl State {
    pub fn load(path: &Path) -> Result<State> {
        match std::fs::read(path) {
            Ok(b) => Ok(serde_json::from_slice(&b).context("imessage.json is damaged")?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.part");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

/// Settings for a pass.
pub struct Options {
    /// Only these chats (guids, or their phone numbers and addresses).
    pub chats: Vec<String>,
    /// On the first pass, how far back to copy.
    pub since_days: i64,
    /// Send the owner's replies (off: copy only).
    pub send: bool,
}

/// What a pass did.
#[derive(Debug, Default, Serialize)]
pub struct Pass {
    pub copied: usize,
    pub sent: usize,
    pub skipped: usize,
}

fn call(c: &Client, req: Value) -> Result<Value> {
    let v: Value = serde_json::from_str(&c.call_json(&req.to_string()))?;
    if v["ok"] != true {
        bail!(
            "{} failed: {}",
            req["action"],
            v["error"].as_str().unwrap_or("?")
        );
    }
    Ok(v.get("result").cloned().unwrap_or(v))
}

fn wanted(opts: &Options, m: &Message) -> bool {
    opts.chats.is_empty()
        || opts
            .chats
            .iter()
            .any(|c| *c == m.chat || *c == m.chat_name || m.chat.ends_with(&format!(";{c}")))
}

/// The space, made on the first pass: closed, only its owner in it.
fn space(c: &Client, st: &mut State) -> Result<String> {
    if let Some(s) = &st.space {
        return Ok(s.clone());
    }
    let out = call(
        c,
        json!({"action": "create_space", "name": "iMessage", "kind": "secret",
               "topic": "Your iMessage conversations, from your Mac. Only you are in this space."}),
    )?;
    let id = out["space"].as_str().context("no space id")?.to_string();
    st.space = Some(id.clone());
    Ok(id)
}

/// One pass: copy new messages in, then send what the owner wrote.
pub fn pass(
    c: &Client,
    db: &Connection,
    st: &mut State,
    opts: &Options,
    out: &mut dyn Sender,
) -> Result<Pass> {
    let mut done = Pass::default();
    let now = blastfurnace_proto::now_ms();
    if st.started_at == 0 {
        st.started_at = now;
    }
    let space = space(c, st)?;
    let since = if st.last_row == 0 {
        now - opts.since_days.max(0) * 86_400_000
    } else {
        0
    };
    loop {
        let batch = read_since(db, st.last_row, since, 200)?;
        if batch.is_empty() {
            break;
        }
        for m in batch {
            st.last_row = m.rowid;
            if !wanted(opts, &m) {
                done.skipped += 1;
                continue;
            }
            if m.from_me {
                if let Some(i) = st
                    .echo
                    .iter()
                    .position(|(ch, t)| *ch == m.chat && *t == m.text)
                {
                    st.echo.remove(i);
                    continue;
                }
            }
            copy_in(c, st, &space, &m)?;
            done.copied += 1;
        }
    }
    if opts.send {
        done.sent = send_out(c, st, out)?;
    }
    Ok(done)
}

fn copy_in(c: &Client, st: &mut State, space: &str, m: &Message) -> Result<()> {
    let post = match st.posts.get(&m.chat) {
        Some(p) => p.clone(),
        None => {
            let title: String = format!(
                "iMessage with {}",
                if m.chat_name.is_empty() {
                    &m.sender
                } else {
                    &m.chat_name
                }
            )
            .chars()
            .take(180)
            .collect();
            let p = call(
                c,
                json!({"action": "post", "space": space, "title": title,
                       "body": "Messages in this conversation are copied here from your Mac. Write a reply here and it is sent from Messages."}),
            )?;
            let id = p["post"].as_str().context("no post id")?.to_string();
            st.posts.insert(m.chat.clone(), id.clone());
            id
        }
    };
    let who = if m.from_me {
        "You".to_string()
    } else {
        m.sender.clone()
    };
    // Quoted, so a message's @words call nobody here.
    let quoted: String = m
        .text
        .chars()
        .take(MAX_WORDS)
        .collect::<String>()
        .lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let body = if quoted.is_empty() {
        format!("**{who}**")
    } else {
        format!("**{who}**\n{quoted}")
    };
    let files: Vec<String> = m
        .files
        .iter()
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let mut req = json!({"action": "comment", "post": post, "body": body});
    if !files.is_empty() {
        req["files"] = json!(files);
    }
    let made = match call(c, req.clone()) {
        Ok(v) => v,
        // A file that can't be attached: the words still come.
        Err(_) if !files.is_empty() => {
            req.as_object_mut().map(|o| o.remove("files"));
            req["body"] = json!(format!(
                "{body}\n\n_{} attachment(s) left on the Mac_",
                files.len()
            ));
            call(c, req)?
        }
        Err(e) => return Err(e),
    };
    if let Some(id) = made["comment"].as_str() {
        st.written.insert(id.to_string());
    }
    Ok(())
}

/// Sends what the owner wrote on the bridge's posts since it started.
fn send_out(c: &Client, st: &mut State, out: &mut dyn Sender) -> Result<usize> {
    let me = call(c, json!({"action": "status"}))?["account"]["id"]
        .as_str()
        .context("not signed in")?
        .to_string();
    let _ = call(c, json!({"action": "sync"}));
    let mut sent = 0;
    let chats: Vec<(String, String)> = st
        .posts
        .iter()
        .map(|(a, b)| (a.clone(), b.clone()))
        .collect();
    for (chat, post) in chats {
        let tree = call(c, json!({"action": "tree", "post": post, "max_depth": 64}))?;
        let Some(comments) = tree["comments"].as_array() else {
            continue;
        };
        for cm in comments {
            let id = cm["id"].as_str().unwrap_or("").to_string();
            let author = cm["author"]["id"]
                .as_str()
                .or(cm["author"].as_str())
                .unwrap_or("");
            if id.is_empty()
                || author != me
                || cm["deleted"] == true
                || st.written.contains(&id)
                || st.sent.contains(&id)
                || cm["created_at"].as_i64().unwrap_or(0) < st.started_at
            {
                continue;
            }
            if sent >= MAX_SENDS_PER_MINUTE {
                return Ok(sent);
            }
            // Marked first: a send that fails half way is never repeated.
            st.sent.insert(id.clone());
            let text = cm["body"].as_str().unwrap_or("").trim().to_string();
            if !text.is_empty() {
                out.send_text(&chat, &text)?;
                st.echo.push((chat.clone(), text));
                if st.echo.len() > 200 {
                    st.echo.remove(0);
                }
            }
            for f in files_of(c, &post, &id)? {
                out.send_file(&chat, &f)?;
            }
            sent += 1;
        }
    }
    Ok(sent)
}

/// The owner's files on a comment, fetched to a private folder to send.
fn files_of(c: &Client, post: &str, comment: &str) -> Result<Vec<PathBuf>> {
    let list = call(c, json!({"action": "attachments", "post": post}))?;
    let mut out = vec![];
    let dir = std::env::temp_dir().join(format!("blastfurnace-imessage-{}", std::process::id()));
    for a in list.as_array().cloned().unwrap_or_default() {
        if a["target"] != comment {
            continue;
        }
        let name = a["file"]["name"].as_str().unwrap_or("file");
        // A program or script isn't passed on from here.
        if blastfurnace_proto::files::runs_code(name, a["file"]["mime"].as_str().unwrap_or(""))
            .is_some()
        {
            continue;
        }
        std::fs::create_dir_all(&dir)?;
        let got = call(
            c,
            json!({"action": "file_download", "file": a["file"]["id"], "to": dir}),
        )?;
        if let Some(p) = got["path"].as_str() {
            out.push(PathBuf::from(p));
        }
    }
    Ok(out)
}

/// `blastfurnace imessage`: passes every `every` seconds until stopped.
pub fn run(c: &Client, home: &Path, args: &serde_json::Map<String, Value>) -> Result<()> {
    let db_path = args
        .get("db")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(default_db);
    let opts = Options {
        chats: args
            .get("chats")
            .and_then(Value::as_str)
            .map(|s| {
                s.split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        since_days: args
            .get("since_days")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
            .unwrap_or(3),
        send: args
            .get("send")
            .map(|v| v != "false" && v != false)
            .unwrap_or(true),
    };
    let once = args.get("once").is_some_and(|v| v == "true" || v == true);
    let every = args
        .get("every")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(5)
        .max(2);
    let state_path = home.join("imessage.json");
    let mut st = State::load(&state_path)?;
    let db = open_db(&db_path)?;
    let mut app = MessagesApp;
    loop {
        let r = pass(c, &db, &mut st, &opts, &mut app);
        st.save(&state_path)?;
        match r {
            Ok(p) => {
                if p.copied + p.sent > 0 {
                    eprintln!("imessage: {} copied, {} sent", p.copied, p.sent);
                }
            }
            Err(e) if once => return Err(e),
            Err(e) => eprintln!("imessage: {e:#}"),
        }
        if once {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(every));
    }
}

/// The `imessage_sync` action: one pass, for apps that run the bridge
/// themselves (the direct-download Smithy and Syrup).
pub fn sync_action(c: &Client, r: &Value) -> Result<Value> {
    let db = open_db(
        &r["db"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(default_db),
    )?;
    let opts = Options {
        chats: r["chats"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        since_days: r["since_days"].as_i64().unwrap_or(3),
        send: r["send"].as_bool().unwrap_or(true),
    };
    let path = c.dir().join("imessage.json");
    let mut st = State::load(&path)?;
    let done = pass(c, &db, &mut st, &opts, &mut MessagesApp);
    st.save(&path)?;
    let p = done?;
    Ok(json!({"copied": p.copied, "sent": p.sent, "skipped": p.skipped, "space": st.space}))
}

/// The chats Messages has, newest first, to pick from with `chats=`.
pub fn chats(db: &Connection) -> Result<Value> {
    let mut q = db.prepare(
        "SELECT c.guid, COALESCE(NULLIF(c.display_name, ''), c.chat_identifier), c.service_name,
                (SELECT max(m.date) FROM chat_message_join cm JOIN message m ON m.ROWID = cm.message_id WHERE cm.chat_id = c.ROWID)
         FROM chat c ORDER BY 4 DESC LIMIT 200",
    )?;
    let rows = q
        .query_map([], |r| {
            Ok(
                json!({"chat": r.get::<_, String>(0)?, "name": r.get::<_, Option<String>>(1)?,
                      "service": r.get::<_, Option<String>>(2)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}
