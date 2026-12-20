// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What every source is read into before it is planned and written: a
//! bundle of containers (channels, projects, boards, lists), people, and
//! items (messages or issues) with their comments.

use blastfurnace_proto::TaskStatus;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Slack,
    Discord,
    Jira,
    Kintone,
    Asana,
    Trello,
    Monday,
    Linear,
    ClickUp,
    Basecamp,
}

impl Source {
    pub const ALL: [Source; 10] = [
        Source::Asana,
        Source::Basecamp,
        Source::ClickUp,
        Source::Discord,
        Source::Jira,
        Source::Kintone,
        Source::Linear,
        Source::Monday,
        Source::Slack,
        Source::Trello,
    ];

    pub fn parse(s: &str) -> Option<Source> {
        let s = s.trim().to_ascii_lowercase();
        Source::ALL.into_iter().find(|x| x.id() == s)
    }

    pub fn id(self) -> &'static str {
        match self {
            Source::Slack => "slack",
            Source::Discord => "discord",
            Source::Jira => "jira",
            Source::Kintone => "kintone",
            Source::Asana => "asana",
            Source::Trello => "trello",
            Source::Monday => "monday",
            Source::Linear => "linear",
            Source::ClickUp => "clickup",
            Source::Basecamp => "basecamp",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Source::Slack => "Slack",
            Source::Discord => "Discord",
            Source::Jira => "Jira",
            Source::Kintone => "Kintone",
            Source::Asana => "Asana",
            Source::Trello => "Trello",
            Source::Monday => "monday.com",
            Source::Linear => "Linear",
            Source::ClickUp => "ClickUp",
            Source::Basecamp => "Basecamp",
        }
    }

    /// A chat tool: channels become spaces of their own, named `#channel`.
    pub fn is_chat(self) -> bool {
        matches!(self, Source::Slack | Source::Discord)
    }

    /// The project tool connection (tongs) for the same tool, if any.
    pub fn tool(self) -> Option<crate::tongs::Tool> {
        crate::tongs::Tool::parse(self.id())
    }
}

/// A channel, project, board or list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    /// `channel`, `private channel`, `project`, `board`, `list`, `team`.
    pub kind: String,
    pub topic: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
    /// A username in the source, matched against handles.
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Task {
    pub status: String,
    /// The source says it's finished (a completed date, a done category).
    pub done: bool,
    pub cancelled: bool,
    /// Person ids from the bundle, or plain names.
    pub assignees: Vec<String>,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
    pub priority: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Comment {
    pub id: String,
    /// A person id from the bundle, or a plain name.
    pub author: String,
    /// Milliseconds; 0 when unknown.
    pub created: i64,
    pub body: String,
    /// Reaction names (Slack's, such as `+1`).
    pub reactions: Vec<String>,
    pub files: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub id: String,
    /// The source's short name for it, such as `ENG-12`.
    pub key: Option<String>,
    pub container: String,
    pub title: String,
    pub body: String,
    /// A person id from the bundle, or a plain name.
    pub author: String,
    /// Milliseconds; 0 when unknown.
    pub created: i64,
    pub url: String,
    /// A tracked item (an issue, card, task) rather than a message.
    pub task: Option<Task>,
    /// Its sprint, epic or parent, fields and status, from sources that
    /// have them (Jira's and Linear's APIs, Linear's CSV). A status
    /// without a category there goes by its name.
    pub pm: Option<Box<crate::tongs::Pm>>,
    /// Labels: the source's own, and lists, sprints and epics as `kind:name`.
    pub labels: Vec<String>,
    pub comments: Vec<Comment>,
    pub reactions: Vec<String>,
    /// (name, link).
    pub files: Vec<(String, String)>,
    /// More facts for the imported card, such as a Discord embed.
    pub extra: Vec<(String, String)>,
    /// Files to fetch and attach while importing (Kintone's).
    pub get: Vec<crate::tongs::kintone::FileRef>,
    /// Its comments were asked for, so a later import can ask for others'
    /// first (Kintone).
    pub comments_read: bool,
    /// Pinned in the source; the import pins it too (feature `pins`).
    pub pinned: bool,
}

/// A role from the source (Discord's), kept for mapping to roles later.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceRole {
    pub id: String,
    pub name: String,
    pub color: String,
    pub position: i64,
    /// Person ids from the bundle.
    pub members: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub source: Source,
    /// What the ids are unique within (a Jira site, a Slack workspace);
    /// often empty.
    pub scope: String,
    pub containers: Vec<Container>,
    pub people: Vec<Person>,
    pub items: Vec<Item>,
    pub warnings: Vec<String>,
    /// The tool's address, when its ids are only unique there (Jira).
    pub base: String,
    pub roles: Vec<SourceRole>,
    /// Direct messages (a Discord data package): container id → the other
    /// people in it (person ids). These become direct messages here.
    pub dms: std::collections::HashMap<String, Vec<String>>,
    /// Whose own data this is (a Discord data package): their person id.
    /// They are the person importing it.
    pub owner: Option<String>,
    /// Files that came in the export, to attach: (item or comment id,
    /// name, bytes).
    pub media: Vec<(String, String, Vec<u8>)>,
    /// More for the preview's answer, such as a Kintone app's fields.
    pub more: Value,
}

impl Bundle {
    pub fn new(source: Source) -> Bundle {
        Bundle {
            source,
            scope: String::new(),
            base: String::new(),
            containers: vec![],
            people: vec![],
            items: vec![],
            warnings: vec![],
            roles: vec![],
            dms: Default::default(),
            owner: None,
            media: vec![],
            more: Value::Null,
        }
    }

    pub fn person(&self, id: &str) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }

    /// A person's name for text, from an id or a plain name.
    pub fn name_of(&self, who: &str) -> String {
        match self.person(who) {
            Some(p) => p.name.clone(),
            None => who.to_string(),
        }
    }

    /// Adds a container once; answers its id.
    pub fn container(&mut self, id: &str, name: &str, kind: &str) -> String {
        if !self.containers.iter().any(|c| c.id == id) {
            self.containers.push(Container {
                id: id.into(),
                name: name.into(),
                kind: kind.into(),
                topic: String::new(),
            });
        }
        id.to_string()
    }

    /// Adds a person by name (and email) once; answers their id.
    pub fn person_named(&mut self, name: &str, email: Option<&str>) -> String {
        let name = name.trim();
        let email = email.map(str::trim).filter(|e| e.contains('@'));
        if let Some(p) = self.people.iter_mut().find(|p| {
            p.name.eq_ignore_ascii_case(name) || (email.is_some() && p.email.as_deref() == email)
        }) {
            if p.email.is_none() {
                p.email = email.map(str::to_string);
            }
            return p.id.clone();
        }
        let id = format!("name:{}", name.to_lowercase());
        self.people.push(Person {
            id: id.clone(),
            name: name.to_string(),
            email: email.map(str::to_string),
            handle: None,
        });
        id
    }

    pub fn comments(&self) -> usize {
        self.items.iter().map(|i| i.comments.len()).sum()
    }
}

/// A source's status as a task status.
pub fn status_of(status: &str, done: bool, cancelled: bool) -> TaskStatus {
    if cancelled {
        return TaskStatus::Cancelled;
    }
    let s = status.trim().to_ascii_lowercase();
    if [
        "cancel",
        "won't",
        "wont",
        "duplicate",
        "rejected",
        "declined",
    ]
    .iter()
    .any(|w| s.contains(w))
    {
        return TaskStatus::Cancelled;
    }
    if done
        || crate::tongs::done_name(&s)
        || [
            "done", "complete", "closed", "resolved", "released", "shipped",
        ]
        .iter()
        .any(|w| s.contains(w))
    {
        return TaskStatus::Done;
    }
    if [
        "progress", "doing", "review", "started", "active", "testing", "qa", "working",
    ]
    .iter()
    .any(|w| s.contains(w))
    {
        return TaskStatus::Doing;
    }
    TaskStatus::Todo
}

pub fn status_str(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Todo => "todo",
        TaskStatus::Doing => "doing",
        TaskStatus::Done => "done",
        TaskStatus::Cancelled => "cancelled",
    }
}

pub fn parse_status(s: &str) -> Option<TaskStatus> {
    Some(match s.trim().to_ascii_lowercase().as_str() {
        "todo" => TaskStatus::Todo,
        "doing" => TaskStatus::Doing,
        "done" => TaskStatus::Done,
        "cancelled" | "canceled" => TaskStatus::Cancelled,
        _ => return None,
    })
}

/// A source's priority as 0 (none or low) to 3 (most urgent).
pub fn priority_of(p: Option<&str>) -> u8 {
    let p = p.unwrap_or("").trim().to_ascii_lowercase();
    if p.is_empty() {
        return 0;
    }
    if ["urgent", "highest", "critical", "blocker", "p0", "asap"]
        .iter()
        .any(|w| p.contains(w))
        || p == "1"
    {
        3
    } else if p.contains("high") || p == "p1" || p == "2" {
        2
    } else if ["medium", "normal", "p2"].iter().any(|w| p.contains(w)) || p == "3" {
        1
    } else {
        0
    }
}

/// Milliseconds from the date forms exports use; 0 when it can't be read.
pub fn time_of(t: &str) -> i64 {
    let t = t.trim();
    if t.is_empty() {
        return 0;
    }
    // Unix time: seconds (10 digits), milliseconds (13), Slack's "1355517523.000005".
    if let Some((secs, frac)) = t.split_once('.') {
        if secs.len() >= 9
            && secs.bytes().all(|b| b.is_ascii_digit())
            && frac.bytes().all(|b| b.is_ascii_digit())
        {
            return secs.parse::<i64>().unwrap_or(0) * 1000
                + frac
                    .get(..3)
                    .and_then(|f| format!("{f:0<3}").parse().ok())
                    .unwrap_or(0);
        }
    }
    if t.len() >= 9 && t.len() <= 13 && t.bytes().all(|b| b.is_ascii_digit()) {
        let n: i64 = t.parse().unwrap_or(0);
        return if t.len() >= 12 { n } else { n * 1000 };
    }
    let ms = crate::tongs::ms_of(t);
    if ms != 0 {
        return ms;
    }
    // Discord's data package: "2026-03-01 10:00:00.123000+00:00".
    for f in ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%:z"] {
        if let Some(ms) = blastfurnace_proto::time::parse_offset(t, f) {
            return ms;
        }
    }
    let up = t.replace(" am", " AM").replace(" pm", " PM");
    for f in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%d/%b/%y %I:%M %p",
        "%d/%b/%y %H:%M",
        "%d/%b/%Y %I:%M %p",
        "%d/%b/%Y %H:%M",
        "%m/%d/%Y, %I:%M:%S %p",
        "%m/%d/%Y %I:%M %p",
        "%m/%d/%Y %H:%M",
        "%d.%m.%Y %H:%M",
    ] {
        if let Some(ms) = blastfurnace_proto::time::parse_utc(&up, f) {
            return ms;
        }
    }
    match day_of(t) {
        Some(d) => crate::tongs::noon_ms(&d).unwrap_or(0),
        None => 0,
    }
}

/// `YYYY-MM-DD` from the date forms exports use.
pub fn day_of(t: &str) -> Option<String> {
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(d) = crate::tongs::day_of(t) {
        return Some(d);
    }
    let first = t.split([' ', 'T', ',']).next().unwrap_or(t);
    for f in [
        "%d/%b/%y", "%d/%b/%Y", "%m/%d/%Y", "%d.%m.%Y", "%Y/%m/%d", "%b %d %Y",
    ] {
        if let Some(d) = blastfurnace_proto::time::parse_date(first, f) {
            return Some(d.strftime("%Y-%m-%d").to_string());
        }
    }
    let ms = time_of_strict(t);
    (ms != 0).then(|| blastfurnace_proto::time::day(ms).unwrap_or_else(|| "1970-01-01".into()))
}

fn time_of_strict(t: &str) -> i64 {
    if t.bytes().all(|b| b.is_ascii_digit()) {
        return time_of(t);
    }
    crate::tongs::ms_of(t)
}

/// A time for people: `2024-02-13 10:15 UTC`, or "an unknown date".
pub fn when(ms: i64) -> String {
    if ms <= 0 {
        return "an unknown date".into();
    }
    blastfurnace_proto::time::minute_utc(ms).unwrap_or_else(|| "an unknown date".into())
}

/// A label as tasks take it: short, one line.
pub fn label(s: &str) -> Option<String> {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return None;
    }
    let mut end = s.len().min(40);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    Some(s[..end].to_string())
}

pub fn container_json(c: &Container, items: usize) -> Value {
    json!({"id": c.id, "name": c.name, "kind": c.kind, "items": items})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_days() {
        assert_eq!(time_of("1355517523.000005"), 1_355_517_523_000);
        assert_eq!(time_of("1707819300000"), 1_707_819_300_000);
        assert_eq!(time_of("1707819300"), 1_707_819_300_000);
        assert_eq!(when(time_of("13/Feb/24 10:15 AM")), "2024-02-13 10:15 UTC");
        assert_eq!(
            when(time_of("2024-02-13T10:15:00.000Z")),
            "2024-02-13 10:15 UTC"
        );
        assert_eq!(when(time_of("2024-02-13 22:15")), "2024-02-13 22:15 UTC");
        assert_eq!(day_of("13/Feb/24").as_deref(), Some("2024-02-13"));
        assert_eq!(day_of("02/13/2024").as_deref(), Some("2024-02-13"));
        assert_eq!(
            day_of("2024-02-13T10:00:00.000Z").as_deref(),
            Some("2024-02-13")
        );
        assert_eq!(day_of("1707819300000").as_deref(), Some("2024-02-13"));
        assert_eq!(day_of("someday"), None);
        assert_eq!(when(0), "an unknown date");
        // Two-digit years run 1970 to 2069; offsets with or without a colon.
        assert_eq!(when(time_of("13/Feb/69 10:15")), "2069-02-13 10:15 UTC");
        assert_eq!(when(time_of("13/Feb/70 10:15")), "1970-02-13 10:15 UTC");
        assert_eq!(day_of("13/Feb/69").as_deref(), Some("2069-02-13"));
        assert_eq!(
            when(time_of("2026-03-01 10:00:00.123000+05:30")),
            "2026-03-01 04:30 UTC"
        );
        assert_eq!(
            when(time_of("2026-03-01 10:00:00-0300")),
            "2026-03-01 13:00 UTC"
        );
        assert_eq!(
            when(time_of("02/13/2024, 1:15:00 PM")),
            "2024-02-13 13:15 UTC"
        );
    }

    #[test]
    fn statuses_and_priorities() {
        assert_eq!(status_of("In Progress", false, false), TaskStatus::Doing);
        assert_eq!(status_of("Code review", false, false), TaskStatus::Doing);
        assert_eq!(status_of("Done", false, false), TaskStatus::Done);
        assert_eq!(status_of("Backlog", true, false), TaskStatus::Done);
        assert_eq!(status_of("Won't do", false, false), TaskStatus::Cancelled);
        assert_eq!(status_of("To Do", false, false), TaskStatus::Todo);
        assert_eq!(priority_of(Some("Highest")), 3);
        assert_eq!(priority_of(Some("High")), 2);
        assert_eq!(priority_of(Some("Medium")), 1);
        assert_eq!(priority_of(Some("Low")), 0);
        assert_eq!(priority_of(None), 0);
        assert_eq!(label("  a   b ").as_deref(), Some("a b"));
        assert_eq!(label(&"x".repeat(60)).unwrap().len(), 40);
    }
}
