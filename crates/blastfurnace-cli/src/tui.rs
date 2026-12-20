// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace tui` (or plain `blastfurnace` in a terminal): Blastfurnace for people who
//! live in a shell, on macOS or Linux. One scrolling view and a prompt at
//! the bottom, in the manner of Claude Code: arrows move, Enter opens,
//! Esc goes back, typing replies, and `/` starts a command.

use anyhow::Result;
use blastfurnace_client::Client;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Terminal;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

const EMBER: Color = Color::Rgb(232, 120, 48);
const DIM: Color = Color::DarkGray;

#[derive(Clone, PartialEq)]
enum Screen {
    Home,
    Post(String),
    Search(String),
    Tasks,
    Lists,
    List(String),
    Runs,
    Help,
}

/// What a row does when picked.
#[derive(Clone, Default)]
enum Target {
    #[default]
    None,
    Post(String),
    Comment(String),
    Run(Value),
    Task(String),
    List(String),
    Item(String),
    Hit(Value),
}

#[derive(Default)]
struct Row {
    lines: Vec<Line<'static>>,
    target: Target,
}

impl Row {
    fn text(lines: Vec<Line<'static>>) -> Self {
        Row {
            lines,
            target: Target::None,
        }
    }
    fn selectable(&self) -> bool {
        !matches!(self.target, Target::None)
    }
}

struct App {
    client: Arc<Client>,
    stack: Vec<Screen>,
    rows: Vec<Row>,
    sel: usize,
    scroll: usize,
    input: String,
    cursor: usize,
    toast: Option<(String, Instant)>,
    me: Value,
    needs_you: i64,
    /// The data the current screen was drawn from.
    data: Value,
    width: u16,
    quit: bool,
    dirty: Arc<AtomicBool>,
}

fn call(c: &Client, req: Value) -> Result<Value> {
    let out: Value = serde_json::from_str(&c.call_json(&req.to_string()))?;
    if out["ok"] == true {
        Ok(out["result"].clone())
    } else {
        anyhow::bail!("{}", out["error"].as_str().unwrap_or("failed"))
    }
}

fn st(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// Wraps text to a width, counting wide (CJK) characters as two columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        let mut w = 0;
        for word in para.split_inclusive(' ') {
            let ww: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
            if w + ww > width && !line.is_empty() {
                out.push(std::mem::take(&mut line).trim_end().to_string());
                w = 0;
            }
            if ww > width {
                // A long word, or CJK text with no spaces: break by character.
                for ch in word.chars() {
                    let cw = ch.width().unwrap_or(0);
                    if w + cw > width {
                        out.push(std::mem::take(&mut line));
                        w = 0;
                    }
                    line.push(ch);
                    w += cw;
                }
            } else {
                line.push_str(word);
                w += ww;
            }
        }
        out.push(line.trim_end().to_string());
    }
    out
}

fn ago(ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let s = (now - ms).max(0) / 1000;
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn heat_span(card: &Value) -> Option<Span<'static>> {
    let label = st(&card["heat"]["label"]).to_string();
    if label.is_empty() {
        return None;
    }
    let color = match st(&card["heat"]["level"]) {
        "wildfire" => Color::Red,
        "flame" | "on_fire" => Color::LightRed,
        _ => EMBER,
    };
    Some(Span::styled(
        format!(" {label} "),
        Style::default().fg(Color::Black).bg(color),
    ))
}

impl App {
    fn screen(&self) -> Screen {
        self.stack.last().cloned().unwrap_or(Screen::Home)
    }

    fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), Instant::now()));
    }

    fn go(&mut self, s: Screen) {
        if self.screen() != s {
            self.stack.push(s);
        }
        self.sel = 0;
        self.scroll = 0;
        self.reload();
    }

    fn back(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
            self.sel = 0;
            self.scroll = 0;
            self.reload();
        }
    }

    fn reload(&mut self) {
        let w = self.width.saturating_sub(4) as usize;
        let r = match self.screen() {
            Screen::Home => self.home(w),
            Screen::Post(id) => self.post(&id, w),
            Screen::Search(q) => self.search(&q, w),
            Screen::Tasks => self.tasks(),
            Screen::Lists => self.lists(),
            Screen::List(id) => self.list(&id),
            Screen::Runs => self.runs(w),
            Screen::Help => Ok(help()),
        };
        match r {
            Ok(rows) => self.rows = rows,
            Err(e) => {
                self.rows = vec![Row::text(vec![Line::styled(
                    format!("Couldn't load this: {e}"),
                    Style::default().fg(Color::Red),
                )])];
            }
        }
        if let Ok(me) = call(&self.client, json!({"action": "status"})) {
            self.me = me;
        }
        if let Ok(n) = call(&self.client, json!({"action": "needs_you_count"})) {
            let n = n.as_i64().or_else(|| n["count"].as_i64()).unwrap_or(0);
            if n > self.needs_you {
                print!("\x07");
                self.say(format!(
                    "{} new thing{} need{} you",
                    n - self.needs_you,
                    if n - self.needs_you == 1 { "" } else { "s" },
                    if n - self.needs_you == 1 { "s" } else { "" }
                ));
            }
            self.needs_you = n;
        }
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        if !self.rows.get(self.sel).is_some_and(Row::selectable) {
            self.step(1);
        }
    }

    fn card_row(&self, item: &Value, w: usize) -> Row {
        let card = if item["card"].is_object() {
            &item["card"]
        } else {
            item
        };
        let mut first = vec![];
        if card["unread"].as_bool().unwrap_or(false)
            || card["new_comments"].as_i64().unwrap_or(0) > 0
        {
            first.push(Span::styled("● ", Style::default().fg(EMBER)));
        } else {
            first.push(Span::raw("  "));
        }
        first.push(Span::styled(
            st(&card["title"]).to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        if let Some(h) = heat_span(card) {
            first.push(Span::raw(" "));
            first.push(h);
        }
        let mut meta = format!(
            "{} · {} · {} · {} repl{}",
            st(&card["space_name"]),
            st(&card["author"]["name"]),
            ago(card["activity_at"].as_i64().unwrap_or(0)),
            card["comment_count"].as_i64().unwrap_or(0),
            if card["comment_count"].as_i64() == Some(1) {
                "y"
            } else {
                "ies"
            }
        );
        if let Some(r) = item["reasons"].as_array() {
            let why: Vec<&str> = r.iter().filter_map(Value::as_str).collect();
            if !why.is_empty() {
                meta.push_str(" · ");
                meta.push_str(&why.join(", "));
            }
        }
        let mut lines = vec![Line::from(first)];
        for l in wrap(&meta, w.saturating_sub(2)).into_iter().take(2) {
            lines.push(Line::styled(format!("  {l}"), Style::default().fg(DIM)));
        }
        let preview = st(&card["preview"]).replace('\n', " ");
        if !preview.is_empty() {
            if let Some(l) = wrap(&preview, w.saturating_sub(2)).into_iter().next() {
                lines.push(Line::raw(format!("  {l}")));
            }
        }
        Row {
            lines,
            target: Target::Post(st(&card["id"]).to_string()),
        }
    }

    fn header(t: &str, n: usize) -> Row {
        Row::text(vec![
            Line::raw(""),
            Line::from(vec![
                Span::styled(
                    t.to_string(),
                    Style::default().fg(EMBER).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if n > 0 {
                        format!("  {n}")
                    } else {
                        String::new()
                    },
                    Style::default().fg(DIM),
                ),
            ]),
        ])
    }

    fn home(&mut self, w: usize) -> Result<Vec<Row>> {
        let l = call(&self.client, json!({"action": "lanes"}))?;
        let mut rows = vec![];
        for (key, name) in [
            ("needs_you", "Needs you"),
            ("agent_reports", "Apprentices"),
            ("following", "Following"),
            ("everything_else", "Everything else"),
        ] {
            let items = l[key].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                continue;
            }
            rows.push(Self::header(name, items.len()));
            for it in items
                .iter()
                .take(if key == "everything_else" { 30 } else { 50 })
            {
                rows.push(self.card_row(it, w));
            }
        }
        let tasks = l["my_tasks"].as_array().cloned().unwrap_or_default();
        if !tasks.is_empty() {
            rows.push(Self::header("Your tasks", tasks.len()));
            for t in tasks.iter().take(10) {
                rows.push(task_row(t));
            }
        }
        if rows.is_empty() {
            rows.push(Row::text(vec![Line::raw(
                "All quiet at the hearth. Type /new to start a post, or /help.",
            )]));
        }
        self.data = l;
        Ok(rows)
    }

    fn post(&mut self, id: &str, w: usize) -> Result<Vec<Row>> {
        let d = call(&self.client, json!({"action": "tree", "post": id}))?;
        let _ = call(&self.client, json!({"action": "mark_read", "post": id}));
        let card = &d["card"];
        let mut rows = vec![];
        let mut head = vec![];
        let mut t = vec![Span::styled(
            st(&card["title"]).to_string(),
            Style::default()
                .add_modifier(Modifier::BOLD)
                .fg(Color::White),
        )];
        if let Some(h) = heat_span(card) {
            t.push(Span::raw(" "));
            t.push(h);
        }
        if st(&card["state"]) == "resolved" {
            t.push(Span::styled(
                "  ✓ resolved",
                Style::default().fg(Color::Green),
            ));
        }
        head.push(Line::from(t));
        head.push(Line::styled(
            format!(
                "{} · {} · {}",
                st(&card["space_name"]),
                st(&card["author"]["name"]),
                ago(card["created_at"].as_i64().unwrap_or(0))
            ),
            Style::default().fg(DIM),
        ));
        head.push(Line::raw(""));
        head.extend(body_lines(st(&d["body"]), w, 0));
        if let Some(r) = reactions(&card["reactions"]) {
            head.push(r);
        }
        rows.push(Row {
            lines: head,
            target: Target::Post(id.to_string()),
        });
        for r in d["runs"].as_array().into_iter().flatten() {
            let state = st(&r["state"]);
            let color = match state {
                "needs_approval" => EMBER,
                "failed" => Color::Red,
                "done" => Color::Green,
                _ => Color::Cyan,
            };
            let mut lines = vec![Line::from(vec![
                Span::styled("⚒ ", Style::default().fg(color)),
                Span::styled(
                    format!("@{}", st(&r["agent"]["handle"])),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", state.replace('_', " ")),
                    Style::default().fg(color),
                ),
            ])];
            if let Some(s) = r["summary"].as_str() {
                for l in wrap(s, w.saturating_sub(4)) {
                    lines.push(Line::raw(format!("  {l}")));
                }
            }
            if state == "needs_approval" {
                lines.push(Line::styled(
                    "  /approve or /reject",
                    Style::default().fg(EMBER),
                ));
            }
            rows.push(Row {
                lines,
                target: Target::Run(r.clone()),
            });
        }
        for t in d["tasks"].as_array().into_iter().flatten() {
            rows.push(task_row(t));
        }
        for c in d["comments"].as_array().into_iter().flatten() {
            let depth = c["depth"].as_u64().unwrap_or(0) as usize;
            let indent = "│ ".repeat(depth.min(8));
            let mut lines = vec![Line::from(vec![
                Span::styled(indent.clone(), Style::default().fg(DIM)),
                Span::styled(
                    st(&c["author"]["name"]).to_string(),
                    Style::default().add_modifier(Modifier::BOLD).fg(
                        if c["author"]["agent"] == true {
                            Color::Magenta
                        } else {
                            Color::White
                        },
                    ),
                ),
                Span::styled(
                    format!("  {}", ago(c["created_at"].as_i64().unwrap_or(0))),
                    Style::default().fg(DIM),
                ),
                Span::styled(
                    if c["unread"] == true { "  new" } else { "" }.to_string(),
                    Style::default().fg(EMBER),
                ),
            ])];
            for l in body_lines(st(&c["body"]), w.saturating_sub(indent.len()), 0) {
                let mut spans = vec![Span::styled(indent.clone(), Style::default().fg(DIM))];
                spans.extend(l.spans);
                lines.push(Line::from(spans));
            }
            if let Some(mut r) = reactions(&c["reactions"]) {
                r.spans
                    .insert(0, Span::styled(indent.clone(), Style::default().fg(DIM)));
                lines.push(r);
            }
            rows.push(Row {
                lines,
                target: Target::Comment(st(&c["id"]).to_string()),
            });
        }
        rows.push(Row::text(vec![Line::raw(""), Line::styled("Type to reply to the highlighted comment (or the post). /react 👍, /open, /task, /resolve", Style::default().fg(DIM))]));
        self.data = d;
        Ok(rows)
    }

    fn search(&mut self, q: &str, w: usize) -> Result<Vec<Row>> {
        let r = call(
            &self.client,
            json!({"action": "find", "query": q, "limit": 40}),
        )?;
        let hits = r["hits"].as_array().cloned().unwrap_or_default();
        let mut rows = vec![Self::header(
            &format!("Search: {q}"),
            r["total"].as_u64().unwrap_or(0) as usize,
        )];
        for h in hits {
            let mut lines = vec![Line::from(vec![
                Span::styled(format!("{:<8}", st(&h["kind"])), Style::default().fg(EMBER)),
                Span::styled(
                    st(&h["post_title"]).to_string(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", st(&h["space_name"])),
                    Style::default().fg(DIM),
                ),
            ])];
            for l in wrap(st(&h["snippet"]), w.saturating_sub(8))
                .into_iter()
                .take(2)
            {
                lines.push(Line::raw(format!("        {l}")));
            }
            rows.push(Row {
                lines,
                target: Target::Hit(h),
            });
        }
        Ok(rows)
    }

    fn tasks(&mut self) -> Result<Vec<Row>> {
        let t = call(&self.client, json!({"action": "tasks", "mine": true}))?;
        let all = call(&self.client, json!({"action": "tasks"}))?;
        let mut rows = vec![Self::header("Your tasks", t.as_array().map_or(0, Vec::len))];
        rows.extend(t.as_array().into_iter().flatten().map(task_row));
        rows.push(Self::header(
            "Open in your spaces",
            all.as_array().map_or(0, Vec::len),
        ));
        rows.extend(all.as_array().into_iter().flatten().map(task_row));
        rows.push(Row::text(vec![
            Line::raw(""),
            Line::styled(
                "/done, /doing or /todo sets the highlighted task. Enter opens its post.",
                Style::default().fg(DIM),
            ),
        ]));
        Ok(rows)
    }

    fn runs(&mut self, w: usize) -> Result<Vec<Row>> {
        let a = call(&self.client, json!({"action": "activity"}))?;
        let mut rows = vec![Self::header("Apprentices at work", 0)];
        for r in a["agents"]
            .as_array()
            .or(a["runs"].as_array())
            .into_iter()
            .flatten()
        {
            let line = format!(
                "⚒ @{}  {}  {}",
                st(&r["agent"]["handle"]).trim(),
                st(&r["state"]).replace('_', " "),
                st(&r["post_title"])
            );
            rows.push(Row {
                lines: wrap(&line, w).into_iter().map(Line::raw).collect(),
                target: Target::Post(st(&r["post"]).to_string()),
            });
        }
        if rows.len() == 1 {
            rows.push(Row::text(vec![Line::raw("No agents at work right now.")]));
        }
        Ok(rows)
    }

    fn lists(&mut self) -> Result<Vec<Row>> {
        let l = call(&self.client, json!({"action": "lists"}))?;
        let mut rows = vec![Self::header("Lists", l.as_array().map_or(0, Vec::len))];
        for x in l.as_array().into_iter().flatten() {
            rows.push(Row {
                lines: vec![Line::from(vec![
                    Span::styled("▦ ", Style::default().fg(EMBER)),
                    Span::styled(
                        st(&x["name"]).to_string(),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  {} · {} items", st(&x["space_name"]), x["items"]),
                        Style::default().fg(DIM),
                    ),
                ])],
                target: Target::List(st(&x["id"]).to_string()),
            });
        }
        Ok(rows)
    }

    fn list(&mut self, id: &str) -> Result<Vec<Row>> {
        let d = call(&self.client, json!({"action": "list", "list": id}))?;
        let cols = d["list"]["columns"].as_array().cloned().unwrap_or_default();
        let names = d["names"].clone();
        let w = (self.width.saturating_sub(4) as usize / cols.len().max(1)).clamp(8, 30);
        let cell = |s: &str| -> String {
            let mut out = String::new();
            let mut used = 0;
            for ch in s.chars() {
                let cw = ch.width().unwrap_or(0);
                if used + cw > w - 2 {
                    out.push('…');
                    used += 1;
                    break;
                }
                out.push(ch);
                used += cw;
            }
            out + &" ".repeat(w.saturating_sub(used))
        };
        let mut rows = vec![Self::header(
            st(&d["list"]["name"]),
            d["items"].as_array().map_or(0, Vec::len),
        )];
        rows.push(Row::text(vec![Line::styled(
            cols.iter()
                .map(|c| cell(st(&c["name"])))
                .collect::<String>(),
            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )]));
        for it in d["items"].as_array().into_iter().flatten() {
            let text: String = cols
                .iter()
                .map(|c| {
                    let v = st(&it["values"][st(&c["id"])]);
                    cell(names[v].as_str().unwrap_or(v))
                })
                .collect();
            rows.push(Row {
                lines: vec![Line::raw(text)],
                target: Target::Item(st(&it["id"]).to_string()),
            });
        }
        rows.push(Row::text(vec![
            Line::raw(""),
            Line::styled(
                "/add Title · /set Status=Done · /set Owner=@ken · /remove",
                Style::default().fg(DIM),
            ),
        ]));
        self.data = d;
        Ok(rows)
    }

    fn step(&mut self, dir: i32) {
        if self.rows.is_empty() {
            return;
        }
        let mut i = self.sel as i32;
        loop {
            i += dir;
            if i < 0 || i >= self.rows.len() as i32 {
                return;
            }
            if self.rows[i as usize].selectable() {
                self.sel = i as usize;
                return;
            }
        }
    }

    fn selected(&self) -> Target {
        self.rows
            .get(self.sel)
            .map(|r| r.target.clone())
            .unwrap_or_default()
    }

    fn open_selected(&mut self) {
        match self.selected() {
            Target::Post(p) => self.go(Screen::Post(p)),
            Target::List(l) => self.go(Screen::List(l)),
            Target::Task(t) => {
                let post = self.find_task_post(&t);
                if let Some(p) = post {
                    self.go(Screen::Post(p));
                }
            }
            Target::Hit(h) => {
                let post = st(&h["post"]).to_string();
                if !post.is_empty() {
                    self.go(Screen::Post(post));
                } else if st(&h["kind"]) == "list" {
                    self.go(Screen::List(st(&h["path"]).to_string()));
                } else {
                    self.say(format!(
                        "{} is in the Mac app or `blastfurnace library_read path=…`",
                        st(&h["post_title"])
                    ));
                }
            }
            _ => {}
        }
    }

    fn find_task_post(&self, task: &str) -> Option<String> {
        let all = call(
            &self.client,
            json!({"action": "tasks", "include_closed": true}),
        )
        .ok()?;
        all.as_array()?
            .iter()
            .find(|t| st(&t["id"]) == task)
            .map(|t| st(&t["post"]).to_string())
    }

    fn submit(&mut self) {
        let text = std::mem::take(&mut self.input);
        self.cursor = 0;
        let text = text.trim().to_string();
        if text.is_empty() {
            self.open_selected();
            return;
        }
        if let Some(cmd) = text.strip_prefix('/') {
            self.command(cmd);
            return;
        }
        match self.screen() {
            Screen::Post(p) => {
                let parent = match self.selected() {
                    Target::Comment(c) => Some(c),
                    _ => None,
                };
                match call(
                    &self.client,
                    json!({"action": "comment", "post": p, "parent": parent, "body": text}),
                ) {
                    Ok(_) => {
                        self.say("Replied");
                        self.reload();
                    }
                    Err(e) => self.say(format!("Not sent: {e}")),
                }
            }
            _ => self.go(Screen::Search(text)),
        }
    }

    fn command(&mut self, cmd: &str) {
        let (name, arg) = cmd
            .split_once(' ')
            .map_or((cmd, ""), |(a, b)| (a, b.trim()));
        let result: Result<String> = (|| {
            Ok(match name {
                "q" | "quit" | "exit" => {
                    self.quit = true;
                    String::new()
                }
                "h" | "home" => {
                    self.stack.truncate(1);
                    self.go(Screen::Home);
                    String::new()
                }
                "help" | "?" => {
                    self.go(Screen::Help);
                    String::new()
                }
                "s" | "search" | "find" => {
                    self.go(Screen::Search(arg.to_string()));
                    String::new()
                }
                "tasks" | "t" => {
                    self.go(Screen::Tasks);
                    String::new()
                }
                "lists" | "l" => {
                    self.go(Screen::Lists);
                    String::new()
                }
                "runs" | "agents" => {
                    self.go(Screen::Runs);
                    String::new()
                }
                "sync" => {
                    call(&self.client, json!({"action": "sync"}))?;
                    self.reload();
                    "Up to date".into()
                }
                "new" | "post" => {
                    // /new space title -- body
                    let (head, body) = arg.split_once(" -- ").unwrap_or((arg, ""));
                    let (space, title) = head
                        .split_once(' ')
                        .ok_or_else(|| anyhow::anyhow!("/new <space> <title> -- <body>"))?;
                    let spaces = call(&self.client, json!({"action": "spaces"}))?;
                    let sp = spaces
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|s| {
                            st(&s["name"]).eq_ignore_ascii_case(space) || st(&s["id"]) == space
                        })
                        .ok_or_else(|| anyhow::anyhow!("no space called {space}"))?;
                    let r = call(
                        &self.client,
                        json!({"action": "post", "space": sp["id"], "title": title, "body": body}),
                    )?;
                    self.go(Screen::Post(st(&r["post"]).to_string()));
                    "Posted".into()
                }
                "react" | "r" => {
                    let target = match self.selected() {
                        Target::Comment(c) | Target::Post(c) => c,
                        _ => anyhow::bail!("pick a post or comment"),
                    };
                    let emoji = if arg.is_empty() { "👍" } else { arg };
                    call(
                        &self.client,
                        json!({"action": "react", "target": target, "emoji": emoji}),
                    )?;
                    self.reload();
                    format!("Reacted {emoji}")
                }
                "approve" | "reject" => {
                    let run = match self.selected() {
                        Target::Run(r) => r,
                        _ => self.data["runs"]
                            .as_array()
                            .and_then(|a| {
                                a.iter().find(|r| r["state"] == "needs_approval").cloned()
                            })
                            .ok_or_else(|| anyhow::anyhow!("no run waiting for approval here"))?,
                    };
                    let state = if name == "approve" {
                        "running"
                    } else {
                        "stopped"
                    };
                    call(
                        &self.client,
                        json!({"action": "run", "run": run["id"], "post": run["post"], "agent": run["agent"]["handle"], "state": state}),
                    )?;
                    self.reload();
                    if name == "approve" {
                        "Approved".into()
                    } else {
                        "Rejected".into()
                    }
                }
                "resolve" => {
                    let Screen::Post(p) = self.screen() else {
                        anyhow::bail!("open a post first")
                    };
                    let answer = match self.selected() {
                        Target::Comment(c) => Some(c),
                        _ => None,
                    };
                    call(
                        &self.client,
                        json!({"action": "resolve", "post": p, "answer": answer}),
                    )?;
                    self.reload();
                    "Resolved".into()
                }
                "follow" | "unfollow" => {
                    let Screen::Post(p) = self.screen() else {
                        anyhow::bail!("open a post first")
                    };
                    call(
                        &self.client,
                        json!({"action": "follow", "post": p, "on": name == "follow"}),
                    )?;
                    format!(
                        "{}ed",
                        if name == "follow" {
                            "Follow"
                        } else {
                            "Unfollow"
                        }
                    )
                }
                "task" => {
                    let Screen::Post(p) = self.screen() else {
                        anyhow::bail!("open a post first")
                    };
                    let comment = match self.selected() {
                        Target::Comment(c) => Some(c),
                        _ => None,
                    };
                    call(
                        &self.client,
                        json!({"action": "task", "post": p, "title": arg, "comment": comment}),
                    )?;
                    self.reload();
                    "Task made".into()
                }
                "done" | "doing" | "todo" => {
                    let Target::Task(t) = self.selected() else {
                        anyhow::bail!("pick a task")
                    };
                    call(
                        &self.client,
                        json!({"action": "task_status", "task": t, "status": name}),
                    )?;
                    self.reload();
                    format!("Marked {name}")
                }
                "open" | "edit" => self.open_in_editor()?,
                "add" => {
                    let Screen::List(l) = self.screen() else {
                        anyhow::bail!("open a list first")
                    };
                    let first = self.data["list"]["columns"]
                        .as_array()
                        .and_then(|c| c.first())
                        .map(|c| st(&c["id"]).to_string())
                        .unwrap_or_else(|| "title".into());
                    call(
                        &self.client,
                        json!({"action": "list_item", "list": l, "values": {first: arg}}),
                    )?;
                    self.reload();
                    "Added".into()
                }
                "set" => {
                    let Target::Item(i) = self.selected() else {
                        anyhow::bail!("pick an item")
                    };
                    let (k, v) = arg
                        .split_once('=')
                        .ok_or_else(|| anyhow::anyhow!("/set Column=value"))?;
                    call(
                        &self.client,
                        json!({"action": "list_item", "item": i, "values": {k.trim(): v.trim()}}),
                    )?;
                    self.reload();
                    "Changed".into()
                }
                "remove" => {
                    let Target::Item(i) = self.selected() else {
                        anyhow::bail!("pick an item")
                    };
                    call(
                        &self.client,
                        json!({"action": "list_item_remove", "item": i}),
                    )?;
                    self.reload();
                    "Removed".into()
                }
                other => anyhow::bail!("no command /{other}; try /help"),
            })
        })();
        match result {
            Ok(s) if !s.is_empty() => self.say(s),
            Ok(_) => {}
            Err(e) => self.say(format!("{e}")),
        }
    }

    /// Opens the first file the highlighted text names in $VISUAL or $EDITOR.
    fn open_in_editor(&mut self) -> Result<String> {
        let text = match self.selected() {
            Target::Comment(c) => self.data["comments"]
                .as_array()
                .and_then(|a| a.iter().find(|x| st(&x["id"]) == c))
                .map(|x| st(&x["body"]).to_string()),
            _ => Some(format!(
                "{}\n{}",
                st(&self.data["card"]["title"]),
                st(&self.data["body"])
            )),
        }
        .unwrap_or_default();
        let (path, line) =
            file_ref(&text).ok_or_else(|| anyhow::anyhow!("nothing here names a file"))?;
        let found =
            locate(&path).ok_or_else(|| anyhow::anyhow!("{path} isn't under this folder"))?;
        let editor = std::env::var("VISUAL")
            .or_else(|_| std::env::var("EDITOR"))
            .unwrap_or_else(|_| "vi".into());
        suspend(|| {
            let mut parts = editor.split_whitespace();
            let mut cmd = std::process::Command::new(parts.next().unwrap_or("vi"));
            cmd.args(parts);
            let base = std::path::Path::new(&editor)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            match (line, base) {
                (Some(l), "code" | "cursor" | "zed" | "subl") => {
                    cmd.arg(if base == "subl" || base == "zed" {
                        ""
                    } else {
                        "--goto"
                    });
                    cmd.arg(format!("{}:{l}", found.display()));
                }
                (Some(l), _) => {
                    cmd.arg(format!("+{l}")).arg(&found);
                }
                (None, _) => {
                    cmd.arg(&found);
                }
            }
            let _ = cmd.status();
        })?;
        Ok(format!("Opened {}", found.display()))
    }
}

fn task_row(t: &Value) -> Row {
    let mark = match st(&t["status"]) {
        "done" => "☑",
        "doing" => "◐",
        "cancelled" => "☒",
        _ => "☐",
    };
    let owner = t["owner"]["handle"]
        .as_str()
        .map(|h| format!("  @{h}"))
        .unwrap_or_default();
    Row {
        lines: vec![Line::from(vec![
            Span::styled(format!("{mark} "), Style::default().fg(EMBER)),
            Span::raw(st(&t["title"]).to_string()),
            Span::styled(
                format!("{owner}  {}", st(&t["post_title"])),
                Style::default().fg(DIM),
            ),
        ])],
        target: Target::Task(st(&t["id"]).to_string()),
    }
}

fn reactions(v: &Value) -> Option<Line<'static>> {
    let a = v.as_array()?;
    if a.is_empty() {
        return None;
    }
    let s: Vec<String> = a
        .iter()
        .map(|r| format!("{} {}", st(&r["emoji"]), r["count"].as_i64().unwrap_or(1)))
        .collect();
    Some(Line::styled(s.join("  "), Style::default().fg(DIM)))
}

/// Markdown body as lines: code fenced in dim green, the rest wrapped.
fn body_lines(body: &str, w: usize, _depth: usize) -> Vec<Line<'static>> {
    let mut out = vec![];
    let mut code = false;
    for l in body.lines() {
        if l.trim_start().starts_with("```") {
            code = !code;
            out.push(Line::styled(
                if code {
                    format!("┌ {}", l.trim_start().trim_start_matches('`'))
                } else {
                    "└".into()
                },
                Style::default().fg(DIM),
            ));
            continue;
        }
        if code {
            out.push(Line::from(vec![
                Span::styled("│ ", Style::default().fg(DIM)),
                Span::styled(l.to_string(), Style::default().fg(Color::Green)),
            ]));
        } else {
            for x in wrap(l, w) {
                out.push(Line::raw(x));
            }
        }
    }
    out
}

/// The first `path:line` (or path) in a text.
fn file_ref(text: &str) -> Option<(String, Option<u32>)> {
    for word in text.split(|c: char| c.is_whitespace() || "()[]<>`'\",".contains(c)) {
        let w = word.trim_end_matches(['.', ':', ';']);
        let w = w.split('#').next().unwrap_or(w);
        let (p, line) = match w.rsplit_once(':') {
            Some((p, l)) if l.chars().all(|c| c.is_ascii_digit()) && !l.is_empty() => {
                (p, l.parse().ok())
            }
            _ => (w, None),
        };
        let has_ext = p.rsplit_once('.').is_some_and(|(_, e)| {
            !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric())
        });
        if has_ext && (p.contains('/') || line.is_some()) && !p.starts_with("http") {
            return Some((p.to_string(), line));
        }
    }
    None
}

/// Finds a repository path under the current folder (or its git root).
fn locate(path: &str) -> Option<std::path::PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let mut dir = Some(cwd.as_path());
    while let Some(d) = dir {
        let p = d.join(path);
        if p.exists() {
            return Some(p);
        }
        if d.join(".git").exists() {
            break;
        }
        dir = d.parent();
    }
    let abs = std::path::PathBuf::from(path);
    abs.is_absolute().then_some(abs).filter(|p| p.exists())
}

fn help() -> Vec<Row> {
    let lines = [
        ("↑ ↓", "move"),
        ("Enter", "open (or send what you typed)"),
        ("Esc", "back, or clear the prompt"),
        ("Ctrl-C", "quit"),
        (
            "text",
            "replies to the highlighted comment in a post; elsewhere, searches",
        ),
        (
            "/home",
            "needs you, apprentices, following, everything else",
        ),
        (
            "/search words",
            "search everything (kind:code, from:ken, in:space)",
        ),
        ("/new space title -- body", "start a post"),
        ("/react 🔥", "react to the highlighted post or comment"),
        ("/approve  /reject", "an agent run waiting for your OK"),
        ("/resolve", "mark the highlighted comment as the answer"),
        ("/task title", "make a task from the highlighted comment"),
        ("/tasks  /done /doing /todo", "your tasks"),
        (
            "/lists  /add  /set Col=val  /remove",
            "lists and their items",
        ),
        ("/runs", "agents at work"),
        (
            "/open",
            "open the file the highlighted text names in $VISUAL or $EDITOR, at the line",
        ),
        ("/follow  /unfollow  /sync  /quit", ""),
    ];
    let mut rows = vec![App::header("Blastfurnace in the terminal", 0)];
    for (k, v) in lines {
        rows.push(Row::text(vec![Line::from(vec![
            Span::styled(format!("{k:<38}"), Style::default().fg(EMBER)),
            Span::raw(v),
        ])]));
    }
    rows
}

fn suspend(f: impl FnOnce()) -> Result<()> {
    disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), LeaveAlternateScreen)?;
    f();
    enable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), EnterAlternateScreen)?;
    Ok(())
}

fn draw(f: &mut ratatui::Frame, app: &mut App) {
    let area = f.area();
    let [top, main, prompt, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(area);
    let crumb = match app.screen() {
        Screen::Home => "The Hearth".to_string(),
        Screen::Post(_) => format!("Post · {}", st(&app.data["card"]["space_name"])),
        Screen::Search(q) => format!("Search · {q}"),
        Screen::Tasks => "Tasks".into(),
        Screen::Lists => "Lists".into(),
        Screen::List(_) => format!("List · {}", st(&app.data["list"]["name"])),
        Screen::Runs => "Apprentices".into(),
        Screen::Help => "Help".into(),
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " ⚒ Blastfurnace ",
                Style::default()
                    .fg(Color::Black)
                    .bg(EMBER)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(crumb, Style::default().add_modifier(Modifier::BOLD)),
        ])),
        top,
    );
    render_rows(f, app, main);
    let hint = if app.input.is_empty() {
        match app.screen() {
            Screen::Post(_) => "Reply, or /command",
            _ => "Search, or /command (/help)",
        }
    } else {
        ""
    };
    let shown = if app.input.is_empty() {
        Span::styled(hint, Style::default().fg(DIM))
    } else {
        Span::raw(app.input.clone())
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("> ", Style::default().fg(EMBER)),
            shown,
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(DIM)),
        ),
        prompt,
    );
    let before: usize = app
        .input
        .chars()
        .take(app.cursor)
        .map(|c| c.width().unwrap_or(0))
        .sum();
    f.set_cursor_position((prompt.x + 3 + before as u16, prompt.y + 1));
    let who = format!(
        "@{} · {}",
        st(&app.me["account"]["handle"]),
        st(&app.me["server"])
            .trim_start_matches("https://")
            .trim_start_matches("http://")
    );
    let mut spans = vec![Span::styled(who, Style::default().fg(DIM))];
    if app.needs_you > 0 {
        spans.push(Span::styled(
            format!(
                "  ● {} need{} you",
                app.needs_you,
                if app.needs_you == 1 { "s" } else { "" }
            ),
            Style::default().fg(EMBER),
        ));
    }
    let newer = app.me["needs_newer"].as_i64().unwrap_or(0);
    if newer > 0 {
        spans.push(Span::styled(
            format!(
                "  {newer} item{} need{} a newer version",
                if newer == 1 { "" } else { "s" },
                if newer == 1 { "s" } else { "" }
            ),
            Style::default().fg(EMBER),
        ));
    }
    if let Some((t, at)) = &app.toast {
        if at.elapsed() < Duration::from_secs(6) {
            spans.push(Span::raw("   "));
            spans.push(Span::styled(
                t.clone(),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), status);
}

fn render_rows(f: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let h = area.height as usize;
    // Where each row starts, to keep the highlighted one in view.
    let mut starts = Vec::with_capacity(app.rows.len());
    let mut n = 0;
    for r in &app.rows {
        starts.push(n);
        n += r.lines.len();
    }
    if let Some(&s) = starts.get(app.sel) {
        let len = app.rows[app.sel].lines.len();
        if s < app.scroll {
            app.scroll = s;
        } else if s + len > app.scroll + h {
            app.scroll = (s + len).saturating_sub(h);
        }
    }
    let mut lines: Vec<Line> = Vec::with_capacity(n);
    for (i, r) in app.rows.iter().enumerate() {
        for (j, l) in r.lines.iter().enumerate() {
            let mut l = l.clone();
            if i == app.sel && r.selectable() {
                l.spans.insert(
                    0,
                    Span::styled(if j == 0 { "▌" } else { "▏" }, Style::default().fg(EMBER)),
                );
                l = l.style(Style::default().bg(Color::Rgb(40, 32, 28)));
            } else {
                l.spans.insert(0, Span::raw(" "));
            }
            lines.push(l);
        }
    }
    f.render_widget(Paragraph::new(lines).scroll((app.scroll as u16, 0)), area);
}

fn key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Char('c') | KeyCode::Char('d') if ctrl => app.quit = true,
        KeyCode::Char('u') if ctrl => {
            app.input.clear();
            app.cursor = 0;
        }
        KeyCode::Up => app.step(-1),
        KeyCode::Down => app.step(1),
        KeyCode::PageUp => (0..8).for_each(|_| app.step(-1)),
        KeyCode::PageDown => (0..8).for_each(|_| app.step(1)),
        KeyCode::Esc => {
            if app.input.is_empty() {
                app.back();
            } else {
                app.input.clear();
                app.cursor = 0;
            }
        }
        KeyCode::Enter => app.submit(),
        KeyCode::Left => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Right => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
        KeyCode::Home => app.cursor = 0,
        KeyCode::End => app.cursor = app.input.chars().count(),
        KeyCode::Backspace if app.cursor > 0 => {
            let i = app
                .input
                .char_indices()
                .nth(app.cursor - 1)
                .map(|(i, _)| i)
                .unwrap_or(0);
            app.input.remove(i);
            app.cursor -= 1;
        }
        KeyCode::Backspace if app.input.is_empty() => app.back(),
        KeyCode::Char(c) => {
            let i = app
                .input
                .char_indices()
                .nth(app.cursor)
                .map_or(app.input.len(), |(i, _)| i);
            app.input.insert(i, c);
            app.cursor += 1;
        }
        _ => {}
    }
}

pub fn run(client: Client) -> Result<()> {
    let client = Arc::new(client);
    let me = call(&client, json!({"action": "status"}))?;
    if me["account"]["handle"].is_null() {
        anyhow::bail!(
            "not signed in: run `blastfurnace sign_in server=… handle=… password=…` first"
        );
    }
    // Keep up with the server in the background; redraw when something arrives.
    let dirty = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicU64::new(0));
    {
        let (c, d, s) = (client.clone(), dirty.clone(), seen.clone());
        let mut newer = me["needs_newer"].clone();
        std::thread::spawn(move || loop {
            match call(&c, json!({"action": "sync", "wait": 25})) {
                Ok(v) => {
                    let got = v["applied"].as_u64().unwrap_or(0);
                    if got > 0 || v["needs_newer"] != newer {
                        newer = v["needs_newer"].clone();
                        s.fetch_add(got, Ordering::Relaxed);
                        d.store(true, Ordering::Relaxed);
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_secs(10)),
            }
        });
    }
    enable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), EnterAlternateScreen)?;
    let mut term = Terminal::new(ratatui::backend::CrosstermBackend::new(std::io::stdout()))?;
    let width = term.size()?.width;
    let mut app = App {
        client,
        stack: vec![Screen::Home],
        rows: vec![],
        sel: 0,
        scroll: 0,
        input: String::new(),
        cursor: 0,
        toast: None,
        me,
        needs_you: 0,
        data: Value::Null,
        width,
        quit: false,
        dirty: dirty.clone(),
    };
    app.reload();
    app.toast = None;
    let res = (|| -> Result<()> {
        while !app.quit {
            term.draw(|f| draw(f, &mut app))?;
            if event::poll(Duration::from_millis(500))? {
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => key(&mut app, k),
                    Event::Resize(w, _) => {
                        app.width = w;
                        app.reload();
                    }
                    Event::Paste(s) => {
                        app.input.push_str(&s.replace('\n', " "));
                        app.cursor = app.input.chars().count();
                    }
                    _ => {}
                }
            }
            if app.dirty.swap(false, Ordering::Relaxed) && app.input.is_empty() {
                let sel = app.sel;
                app.reload();
                app.sel = sel.min(app.rows.len().saturating_sub(1));
            }
        }
        Ok(())
    })();
    disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), LeaveAlternateScreen)?;
    res
}

/// Draws the screen after some keystrokes as plain text, without a
/// terminal: `blastfurnace tui-snapshot keys="…"`, for scripts and checks.
/// Keys: text as typed, \n for Enter, \e for Esc, \d for Down, \u for Up.
pub fn snapshot(client: Client, width: u16, height: u16, keys: &str) -> Result<String> {
    let client = Arc::new(client);
    let me = call(&client, json!({"action": "status"}))?;
    let mut app = App {
        client,
        stack: vec![Screen::Home],
        rows: vec![],
        sel: 0,
        scroll: 0,
        input: String::new(),
        cursor: 0,
        toast: None,
        me,
        needs_you: 0,
        data: Value::Null,
        width,
        quit: false,
        dirty: Arc::new(AtomicBool::new(false)),
    };
    app.reload();
    app.toast = None;
    let mut chars = keys.chars().peekable();
    while let Some(c) = chars.next() {
        let code = if c == '\\' {
            match chars.next() {
                Some('n') => KeyCode::Enter,
                Some('e') => KeyCode::Esc,
                Some('d') => KeyCode::Down,
                Some('u') => KeyCode::Up,
                Some(o) => KeyCode::Char(o),
                None => break,
            }
        } else {
            KeyCode::Char(c)
        };
        key(&mut app, KeyEvent::new(code, KeyModifiers::NONE));
    }
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
    term.draw(|f| draw(f, &mut app))?;
    let buf = term.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..height {
        let mut line = String::new();
        let mut skip = 0;
        for x in 0..width {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let sym = buf[(x, y)].symbol();
            line.push_str(sym);
            skip = sym
                .chars()
                .map(|c| c.width().unwrap_or(0))
                .sum::<usize>()
                .saturating_sub(1);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_finds_files() {
        assert_eq!(wrap("one two three", 8), vec!["one two", "three"]);
        assert_eq!(wrap("東京オフィスの会議室", 10).len(), 2);
        assert_eq!(
            file_ref("see crates/x/src/net.rs:141 please"),
            Some(("crates/x/src/net.rs".into(), Some(141)))
        );
        assert_eq!(file_ref("v1.4.2 is out, e.g. today"), None);
    }
}
