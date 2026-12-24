// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The person's own coding-agent conversations and code workspaces, read on
//! their own computer so an app (Smithy on the Mac) can index and search
//! them and link them to the code they work on.
//!
//! - `agent_transcript_read` reads one Claude Code (`~/.claude/projects/…
//!   .jsonl`) or Codex (`~/.codex/sessions/…/rollout-*.jsonl[.zst]`)
//!   transcript into plain messages, incrementally (`after_line`).
//! - `agent_transcripts` lists the transcript files under the default roots.
//! - `code_workspace_read` reads a VS Code / T3 Code `.code-workspace` file
//!   (JSONC) or a T3 Code `t3.json`.
//!
//! All three read this machine's files, so they are `ReadLocalFiles` and
//! `PersonsDecision`: never offered to agents over MCP, refused in a client
//! that runs inside a server (connectors), and absent from the web client.
//! Nothing here is uploaded; the app keeps what it indexes on the device.
//! `machines.rs` reads them to answer the person's other machines, where they
//! turned that on.

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

/// The most a transcript may hold, decompressed. Bigger files are refused
/// rather than read without bound.
pub const MAX_TRANSCRIPT_BYTES: u64 = 512 * 1024 * 1024;
/// The longest line kept; longer ones (a pasted image, say) are skipped.
const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;
/// Messages answered by one call unless `max_messages` says otherwise.
const DEFAULT_MAX_MESSAGES: usize = 2000;
/// A message's text is cut here; tool output much shorter.
const MAX_TEXT_CHARS: usize = 64 * 1024;
const MAX_TOOL_CHARS: usize = 500;
/// `agent_transcripts` answers at most this many files, and looks at no
/// more than `MAX_WALK` folder entries.
const MAX_LISTED: usize = 5000;
const MAX_WALK: usize = 200_000;
const MAX_DEPTH: usize = 6;
/// A workspace file bigger than this isn't one.
const MAX_WORKSPACE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    ClaudeCode,
    Codex,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::ClaudeCode => "claude_code",
            Source::Codex => "codex",
        }
    }
}

fn is_transcript_name(name: &str) -> bool {
    name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")
}

/// The source a path suggests: Codex rollouts are `rollout-*.jsonl[.zst]`
/// under `.codex/`; everything else is taken for Claude Code.
fn source_hint(path: &Path) -> Source {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let in_codex = path.components().any(|c| c.as_os_str() == ".codex");
    if in_codex || name.starts_with("rollout-") || name.ends_with(".zst") {
        Source::Codex
    } else {
        Source::ClaudeCode
    }
}

/// Opens a transcript: an absolute path to a regular `.jsonl` or
/// `.jsonl.zst` file (after resolving links), not over the size cap.
fn open_transcript(path: &str) -> Result<(PathBuf, Box<dyn Read>)> {
    let p = Path::new(path);
    ensure!(p.is_absolute(), "invalid: path must be absolute");
    let real = std::fs::canonicalize(p).with_context(|| format!("not_found: {path}"))?;
    let meta = std::fs::metadata(&real)?;
    ensure!(meta.is_file(), "invalid: {path} is not a regular file");
    let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
    ensure!(
        is_transcript_name(name),
        "invalid: a transcript is a .jsonl or .jsonl.zst file"
    );
    let file = std::fs::File::open(&real)?;
    let reader: Box<dyn Read> = if name.ends_with(".zst") {
        // Stream-decoded; the cap below bounds what comes out of it.
        Box::new(
            zstd::stream::read::Decoder::new(file).map_err(|e| anyhow::anyhow!("invalid: {e}"))?,
        )
    } else {
        ensure!(
            meta.len() <= MAX_TRANSCRIPT_BYTES,
            "invalid: {path} is over {} MiB",
            MAX_TRANSCRIPT_BYTES >> 20
        );
        Box::new(file)
    };
    Ok((
        real,
        Box::new(Capped {
            inner: reader,
            left: MAX_TRANSCRIPT_BYTES,
        }),
    ))
}

/// Fails once more than the cap has been read.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n as u64 > self.left {
            return Err(std::io::Error::other(format!(
                "transcript is over {} MiB",
                MAX_TRANSCRIPT_BYTES >> 20
            )));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// One line, or `None` at the end. A line over `MAX_LINE_BYTES` comes back
/// as `Some(None)` (and is consumed to its end).
fn next_line(r: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<Option<Option<()>>> {
    buf.clear();
    let n = r
        .by_ref()
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE_BYTES && buf.last() != Some(&b'\n') {
        // Skip the rest of this overlong line.
        loop {
            let avail = r.fill_buf()?;
            if avail.is_empty() {
                break;
            }
            if let Some(i) = avail.iter().position(|b| *b == b'\n') {
                r.consume(i + 1);
                break;
            }
            let len = avail.len();
            r.consume(len);
        }
        return Ok(Some(None));
    }
    Ok(Some(Some(())))
}

fn ms(ts: Option<&str>) -> Option<i64> {
    blastfurnace_proto::time::parse_rfc3339(ts?)
}

/// Cuts `s` to at most `max` characters, marking the cut.
fn cut(s: &str, max: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s.to_string(),
    }
}

/// Removes `<tag>…</tag>` blocks (an unclosed one runs to the end).
fn strip_tag(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(&open) {
        out.push_str(&rest[..i]);
        rest = match rest[i..].find(&close) {
            Some(j) => &rest[i + j + close.len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Noise an agent's harness puts in the person's own turns.
fn clean_user_text(text: &str) -> String {
    let mut t = text.to_string();
    for tag in [
        "system-reminder",
        "local-command-caveat",
        "environment_context",
        "user_instructions",
    ] {
        t = strip_tag(&t, tag);
    }
    t.trim().to_string()
}

/// Whether text is base64 data rather than words (an inlined image, say).
fn looks_like_blob(s: &str) -> bool {
    s.len() > 2048
        && !s.contains(char::is_whitespace)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
}

struct Reader {
    source: Option<Source>,
    session: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    started_at: Option<i64>,
    title: Option<String>,
    messages: Vec<Value>,
    skipped: u64,
    after_line: u64,
    max: usize,
    done: bool,
    /// The line of the first message left out when `max` was reached.
    cut_line: Option<u64>,
    /// The last user text and whether it came from an `event_msg` (Codex
    /// writes a turn as both in some versions).
    last_user: Option<(String, bool)>,
}

impl Reader {
    fn push(&mut self, line: u64, role: &str, text: String, at: Option<i64>) {
        if line <= self.after_line || text.is_empty() {
            return;
        }
        if self.messages.len() >= self.max {
            self.done = false;
            self.cut_line.get_or_insert(line);
            return;
        }
        let limit = if role == "tool" {
            MAX_TOOL_CHARS
        } else {
            MAX_TEXT_CHARS
        };
        self.messages
            .push(json!({"role": role, "text": cut(&text, limit), "at": at, "line": line}));
    }

    fn meta(
        &mut self,
        session: Option<&str>,
        cwd: Option<&str>,
        branch: Option<&str>,
        at: Option<i64>,
    ) {
        if self.session.is_none() {
            self.session = session.filter(|s| !s.is_empty()).map(str::to_string);
        }
        if self.cwd.is_none() {
            self.cwd = cwd.filter(|s| !s.is_empty()).map(str::to_string);
        }
        if self.branch.is_none() {
            self.branch = branch.filter(|s| !s.is_empty()).map(str::to_string);
        }
        if let Some(t) = at {
            self.started_at = Some(self.started_at.map_or(t, |s| s.min(t)));
        }
    }

    /// One Claude Code event.
    fn claude(&mut self, line: u64, v: &Value) {
        let at = ms(v["timestamp"].as_str());
        let kind = v["type"].as_str().unwrap_or("");
        if matches!(kind, "user" | "assistant" | "system") {
            self.meta(
                v["sessionId"].as_str(),
                v["cwd"].as_str(),
                v["gitBranch"].as_str(),
                at,
            );
        }
        match kind {
            "summary" => {
                if let Some(s) = v["summary"].as_str() {
                    self.title = Some(cut(s, 200));
                }
            }
            "custom-title" | "ai-title" => {
                if let Some(s) = v["customTitle"].as_str().or(v["title"].as_str()) {
                    self.title = Some(cut(s, 200));
                }
            }
            "user" if v["isMeta"] != true => {
                let content = &v["message"]["content"];
                if let Some(s) = content.as_str() {
                    self.push(line, "user", clean_user_text(s), at);
                    return;
                }
                for b in content.as_array().into_iter().flatten() {
                    match b["type"].as_str().unwrap_or("") {
                        "text" => {
                            let t = clean_user_text(b["text"].as_str().unwrap_or(""));
                            self.push(line, "user", t, at);
                        }
                        "tool_result" => {
                            let t = tool_result_text(&b["content"]);
                            let t = clean_user_text(&t);
                            if !t.is_empty() && !looks_like_blob(&t) {
                                self.push(line, "tool", t, at);
                            }
                        }
                        _ => {} // images, documents
                    }
                }
            }
            "assistant" => {
                let content = &v["message"]["content"];
                if let Some(s) = content.as_str() {
                    self.push(line, "assistant", s.trim().to_string(), at);
                    return;
                }
                for b in content.as_array().into_iter().flatten() {
                    match b["type"].as_str().unwrap_or("") {
                        "text" => {
                            let t = b["text"].as_str().unwrap_or("").trim().to_string();
                            self.push(line, "assistant", t, at);
                        }
                        "tool_use" | "server_tool_use" => {
                            let name = b["name"].as_str().unwrap_or("tool");
                            self.push(line, "tool", format!("tool: {name}"), at);
                        }
                        _ => {} // thinking, redacted thinking, images
                    }
                }
            }
            _ => {}
        }
    }

    /// One Codex rollout line.
    fn codex(&mut self, line: u64, v: &Value) {
        let at = ms(v["timestamp"].as_str());
        let p = &v["payload"];
        match v["type"].as_str().unwrap_or("") {
            "session_meta" => {
                let at = ms(p["timestamp"].as_str()).or(at);
                self.meta(
                    p["id"].as_str(),
                    p["cwd"].as_str(),
                    p["git"]["branch"].as_str(),
                    at,
                );
            }
            "turn_context" => {
                self.meta(None, p["cwd"].as_str(), None, at);
            }
            "response_item" => match p["type"].as_str().unwrap_or("") {
                "message" => {
                    let role = p["role"].as_str().unwrap_or("");
                    let text = codex_text(&p["content"]);
                    match role {
                        "user" => self.codex_user(line, &text, false, at),
                        "assistant" => self.push(line, "assistant", text.trim().to_string(), at),
                        _ => {} // developer and system instructions
                    }
                }
                "function_call" | "custom_tool_call" => {
                    let name = p["name"].as_str().unwrap_or("tool");
                    self.push(line, "tool", format!("tool: {name}"), at);
                }
                "local_shell_call" => self.push(line, "tool", "tool: shell".into(), at),
                "function_call_output" | "custom_tool_call_output" => {
                    let out = &p["output"];
                    // Some versions wrap it: {"output": "...", "metadata": …}.
                    let text = match out.as_str() {
                        Some(s) => serde_json::from_str::<Value>(s)
                            .ok()
                            .and_then(|w| w["output"].as_str().map(str::to_string))
                            .unwrap_or_else(|| s.to_string()),
                        None => out["content"]
                            .as_str()
                            .or(out["output"].as_str())
                            .unwrap_or("")
                            .to_string(),
                    };
                    if !looks_like_blob(text.trim()) {
                        self.push(line, "tool", text, at);
                    }
                }
                _ => {} // reasoning and anything new
            },
            "event_msg" if p["type"] == "user_message" => {
                let text = p["message"].as_str().unwrap_or("").to_string();
                self.codex_user(line, &text, true, at);
            }
            _ => {}
        }
    }

    fn codex_user(&mut self, line: u64, text: &str, from_event: bool, at: Option<i64>) {
        let t = clean_user_text(text);
        if t.is_empty() || t.starts_with("# AGENTS.md instructions") {
            return;
        }
        // The same turn written twice, once each way: keep the first.
        if let Some((last, last_event)) = &self.last_user {
            if *last == t && *last_event != from_event {
                self.last_user = None;
                return;
            }
        }
        self.last_user = Some((t.clone(), from_event));
        self.push(line, "user", t, at);
    }
}

fn tool_result_text(c: &Value) -> String {
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    c.as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn codex_text(c: &Value) -> String {
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    c.as_array()
        .into_iter()
        .flatten()
        .filter(|b| {
            matches!(
                b["type"].as_str(),
                Some("input_text" | "output_text" | "text")
            )
        })
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The source a parsed line shows, if it shows one.
fn detect(v: &Value) -> Option<Source> {
    match v["type"].as_str()? {
        "session_meta" | "response_item" | "event_msg" | "turn_context" | "compacted" => {
            Some(Source::Codex)
        }
        _ if v.get("sessionId").is_some() || v.get("leafUuid").is_some() => {
            Some(Source::ClaudeCode)
        }
        "user" | "assistant" => Some(Source::ClaudeCode),
        _ => None,
    }
}

/// `agent_transcript_read {path, after_line?, max_messages?}`.
pub fn read_action(r: &Value) -> Result<Value> {
    let path = r["path"].as_str().context("invalid: path is required")?;
    let after_line = r["after_line"].as_u64().unwrap_or(0);
    let max = r["max_messages"]
        .as_u64()
        .map_or(DEFAULT_MAX_MESSAGES, |m| m.clamp(1, 100_000) as usize);
    let (real, raw) = open_transcript(path)?;
    let hint = source_hint(&real);
    let mut rd = Reader {
        source: None,
        session: None,
        cwd: None,
        branch: None,
        started_at: None,
        title: None,
        messages: vec![],
        skipped: 0,
        after_line,
        max,
        done: true,
        cut_line: None,
        last_user: None,
    };
    let mut input = BufReader::with_capacity(256 * 1024, raw);
    let mut buf = Vec::new();
    let mut lines = 0u64;
    let mut recognised = 0u64;
    loop {
        let got = next_line(&mut input, &mut buf).map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
        let Some(got) = got else { break };
        lines += 1;
        if got.is_none() {
            rd.skipped += 1;
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            rd.skipped += 1;
            continue;
        };
        if !v.is_object() {
            rd.skipped += 1;
            continue;
        }
        let src = match rd.source {
            Some(s) => s,
            None => match detect(&v) {
                Some(s) => {
                    rd.source = Some(s);
                    s
                }
                // Lines before the first telling one: judge by the path.
                None => hint,
            },
        };
        if detect(&v).is_some() {
            recognised += 1;
        }
        match src {
            Source::ClaudeCode => rd.claude(lines, &v),
            Source::Codex => rd.codex(lines, &v),
        }
        // Stop reading once full and the header fields are known.
        if !rd.done && rd.session.is_some() {
            break;
        }
    }
    if lines > 0 && recognised == 0 {
        bail!("invalid: {path} is not a Claude Code or Codex transcript");
    }
    let source = rd.source.unwrap_or(hint);
    let session = rd.session.clone().unwrap_or_else(|| {
        let n = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
        n.trim_end_matches(".zst")
            .trim_end_matches(".jsonl")
            .to_string()
    });
    // When cut short, `lines` is the last line whose messages are all in,
    // so `after_line: lines` next time loses nothing.
    let lines = match rd.cut_line {
        None => lines,
        Some(cut) => {
            let whole: Vec<Value> = rd
                .messages
                .iter()
                .filter(|m| m["line"].as_u64().is_some_and(|l| l < cut))
                .cloned()
                .collect();
            if whole.is_empty() {
                // One line holds more than max_messages: move past it.
                cut
            } else {
                rd.messages = whole;
                cut - 1
            }
        }
    };
    let mut out = json!({
        "source": source.name(),
        "session": session,
        "cwd": rd.cwd,
        "started_at": rd.started_at,
        "messages": rd.messages,
        "lines": lines,
        "skipped": rd.skipped,
        "done": rd.done,
    });
    if let Some(b) = rd.branch {
        out["branch"] = json!(b);
    }
    if let Some(t) = rd.title {
        out["title"] = json!(t);
    }
    Ok(out)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `agent_transcripts {roots?, since?}`.
pub fn list_action(r: &Value) -> Result<Value> {
    let roots: Vec<PathBuf> = match r.get("roots") {
        None | Some(Value::Null) => {
            let h = home().context("invalid: no home folder; give roots")?;
            vec![h.join(".claude/projects"), h.join(".codex/sessions")]
        }
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                let p = PathBuf::from(x.as_str().context("invalid: roots are paths")?);
                ensure!(p.is_absolute(), "invalid: roots must be absolute paths");
                Ok(p)
            })
            .collect::<Result<_>>()?,
        Some(x) => bail!("invalid: roots is a list of folders, not {x}"),
    };
    let since = r["since"].as_i64();
    let mut found: Vec<(i64, Value)> = vec![];
    let mut walked = 0usize;
    let mut stack: Vec<(PathBuf, usize, Option<Source>)> = roots
        .iter()
        .map(|p| {
            let src = p
                .components()
                .any(|c| c.as_os_str() == ".codex")
                .then_some(Source::Codex);
            (p.clone(), 0, src)
        })
        .collect();
    let mut truncated = false;
    while let Some((dir, depth, src)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            walked += 1;
            if walked > MAX_WALK {
                truncated = true;
                break;
            }
            // Links are never followed, so nothing outside the roots is read.
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1, src));
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if !is_transcript_name(name) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            if since.is_some_and(|s| modified < s) {
                continue;
            }
            let source = src.unwrap_or_else(|| source_hint(&path));
            found.push((
                modified,
                json!({
                    "path": path.display().to_string(),
                    "source": source.name(),
                    "size": meta.len(),
                    "modified": modified,
                }),
            ));
        }
        if truncated {
            break;
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    if found.len() > MAX_LISTED {
        found.truncate(MAX_LISTED);
        truncated = true;
    }
    Ok(json!({
        "transcripts": found.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "truncated": truncated,
    }))
}

/// JSON with comments (`//`, `/* */`) and trailing commas, as VS Code
/// writes it, made plain JSON.
pub fn jsonc_to_json(src: &str) -> String {
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => {
                in_str = true;
                out.push(c);
                i += 1;
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 2;
                out.push(b' ');
            }
            b',' => {
                // Drop it if only space and comments come before } or ].
                let mut j = i + 1;
                loop {
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if b.get(j) == Some(&b'/') && b.get(j + 1) == Some(&b'/') {
                        while j < b.len() && b[j] != b'\n' {
                            j += 1;
                        }
                    } else if b.get(j) == Some(&b'/') && b.get(j + 1) == Some(&b'*') {
                        j += 2;
                        while j < b.len() && !(b[j] == b'*' && b.get(j + 1) == Some(&b'/')) {
                            j += 1;
                        }
                        j += 2;
                    } else {
                        break;
                    }
                }
                if !matches!(b.get(j), Some(b'}') | Some(b']')) {
                    out.push(c);
                }
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    // Only ASCII bytes were removed, so this is still UTF-8.
    String::from_utf8(out).unwrap_or_default()
}

/// `a/./b/../c` made `a/c` without touching the disk (the folder may not
/// exist on this machine).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `code_workspace_read {path}`.
pub fn workspace_action(r: &Value) -> Result<Value> {
    let path = r["path"].as_str().context("invalid: path is required")?;
    let p = Path::new(path);
    ensure!(p.is_absolute(), "invalid: path must be absolute");
    let real = std::fs::canonicalize(p).with_context(|| format!("not_found: {path}"))?;
    let meta = std::fs::metadata(&real)?;
    ensure!(meta.is_file(), "invalid: {path} is not a regular file");
    ensure!(
        meta.len() <= MAX_WORKSPACE_BYTES,
        "invalid: {path} is too big for a workspace file"
    );
    let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let t3 = name == "t3.json";
    ensure!(
        t3 || name.ends_with(".code-workspace"),
        "invalid: give a .code-workspace file or a T3 Code t3.json"
    );
    // Folders are relative to the file as named, not where a link points.
    let base = p.parent().map(normalize).unwrap_or_default();
    let text = std::fs::read_to_string(&real)?;
    let v: Value = serde_json::from_str(&jsonc_to_json(&text))
        .map_err(|e| anyhow::anyhow!("invalid: {path} isn't a workspace file: {e}"))?;
    let obj = v
        .as_object()
        .context("invalid: a workspace file is an object")?;
    if t3 {
        // T3 Code's checked-in project settings: the project is its folder.
        let scripts: Vec<&str> = obj
            .get("scripts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str())
            .collect();
        let mut keys: Vec<&String> = obj.keys().filter(|k| *k != "$schema").collect();
        keys.sort();
        return Ok(json!({
            "kind": "t3code",
            "folders": [{"path": base.display().to_string()}],
            "settings_keys": keys,
            "scripts": scripts,
        }));
    }
    let mut folders = vec![];
    for f in obj
        .get("folders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut out = Map::new();
        if let Some(fp) = f["path"].as_str() {
            let fp = Path::new(fp);
            let abs = if fp.is_absolute() {
                normalize(fp)
            } else {
                normalize(&base.join(fp))
            };
            out.insert("path".into(), json!(abs.display().to_string()));
        } else if let Some(uri) = f["uri"].as_str() {
            match uri.strip_prefix("file://") {
                Some(rest) => {
                    // file:///Users/… (an empty host) or file://localhost/…
                    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
                    let decoded = percent_decode(rest);
                    out.insert(
                        "path".into(),
                        json!(normalize(Path::new(&decoded)).display().to_string()),
                    );
                }
                // A remote folder (SSH, containers): no local path.
                None => {
                    out.insert("path".into(), Value::Null);
                    out.insert("uri".into(), json!(uri));
                }
            }
        } else {
            continue;
        }
        if let Some(n) = f["name"].as_str() {
            out.insert("name".into(), json!(n));
        }
        folders.push(Value::Object(out));
    }
    let mut keys: Vec<&String> = obj
        .get("settings")
        .and_then(Value::as_object)
        .map(|m| m.keys().collect())
        .unwrap_or_default();
    keys.sort();
    Ok(json!({"kind": "vscode", "folders": folders, "settings_keys": keys}))
}
