// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A Discord server's history from DiscordChatExporter's JSON: one file per
//! channel or thread (`{guild, channel, messages}`), given as one file or a
//! ZIP of them (with the media folder, if it was exported with media).
//!
//! The mapping follows Slack's. Each channel (text, announcement, forum, a
//! voice channel's chat, or a direct message) becomes a space of its own,
//! named after the channel (with its category when two share a name). A
//! message becomes a post, and a reply a comment on the post its message
//! is in, so a conversation reads as one thread. A thread started from a
//! message becomes comments on that message's post; a thread with no such
//! message (every forum post) becomes a post titled with the thread's name,
//! its first message the body and the rest comments. Joins, boosts, pins
//! notices and other system messages are left out.
//!
//! Reactions come as reactions (an emoji itself; a server's own emoji is
//! left out), pinned messages are pinned, embeds become facts on the
//! imported card, and attachments are listed: a link on Discord's CDN
//! without its signature (`?ex=…&is=…&hm=…`), or, for a file in the export,
//! its name and path in the export; nothing is downloaded. People keep
//! their username as a handle to match, and their server nickname as their
//! name. Roles are kept as a mapping (role → members) for making roles
//! later. Mentions become bold names, and `@everyone` and `@here` don't
//! mention anyone here.

use super::model::{Bundle, Comment, Container, Item, Person, Source, SourceRole};
use super::zip::Archive;
use crate::slack::text;
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek};

/// Message types that are housekeeping, not conversation.
const SKIP: &[&str] = &[
    "RecipientAdd",
    "RecipientRemove",
    "Call",
    "ChannelNameChange",
    "ChannelIconChange",
    "ChannelPinnedMessage",
    "GuildMemberJoin",
    "UserJoin",
    "ThreadCreated",
    "ThreadStarterMessage",
    "ChannelFollowAdd",
    "GuildBoost",
    "GuildBoostTier1",
    "GuildBoostTier2",
    "GuildBoostTier3",
    "GuildDiscoveryDisqualified",
    "GuildDiscoveryRequalified",
    "AutoModerationAction",
    "StageStart",
    "StageEnd",
    "StageTopic",
];

/// Reads every DiscordChatExporter JSON file in a ZIP.
pub fn read<R: Read + Seek>(mut a: Archive<R>) -> Result<Bundle> {
    let names: HashSet<String> = a.entries.iter().map(|e| e.name.clone()).collect();
    let mut files = vec![];
    for e in a.entries.clone() {
        if e.name.to_ascii_lowercase().ends_with(".json") {
            files.push((e.name.clone(), a.read(&e)?));
        }
    }
    read_files(files, &names)
}

struct Export {
    /// The file's folder in the ZIP, for its media's relative paths.
    dir: String,
    guild: String,
    channel: Value,
    messages: Vec<Value>,
}

fn is_thread(kind: &str) -> bool {
    kind.contains("Thread")
}

fn kind_name(kind: &str) -> &'static str {
    match kind {
        "GuildForum" => "forum",
        "GuildNewsChat" | "GuildAnnouncement" => "announcement channel",
        "GuildVoiceChat" | "GuildStageVoice" => "voice channel chat",
        "DirectTextChat" => "direct message",
        "DirectGroupTextChat" => "group direct message",
        _ => "channel",
    }
}

/// Reads DiscordChatExporter JSON files (name, bytes); `in_export` names
/// every file of the export, to tell exported media from missing.
pub fn read_files(files: Vec<(String, Vec<u8>)>, in_export: &HashSet<String>) -> Result<Bundle> {
    let mut b = Bundle::new(Source::Discord);
    let mut exports = vec![];
    for (name, bytes) in files {
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if !v["channel"].is_object() || !v["messages"].is_array() {
            continue;
        }
        exports.push(Export {
            dir: name
                .rsplit_once('/')
                .map(|x| x.0.to_string())
                .unwrap_or_default(),
            guild: v["guild"]["id"].as_str().unwrap_or("").to_string(),
            channel: v["channel"].clone(),
            messages: v["messages"].as_array().cloned().unwrap_or_default(),
        });
    }
    ensure!(
        !exports.is_empty(),
        "invalid: no DiscordChatExporter JSON found; export the server's channels as JSON"
    );
    let guilds: HashSet<&str> = exports.iter().map(|e| e.guild.as_str()).collect();
    if guilds.len() > 1 {
        b.warnings
            .push("The export has channels of more than one Discord server.".into());
    }
    b.scope = exports[0].guild.clone();

    // People and roles, from every message's author and mentions.
    let mut people: HashMap<String, Person> = HashMap::new();
    let mut roles: HashMap<String, SourceRole> = HashMap::new();
    let mut chan_names: HashMap<String, String> = HashMap::new();
    for e in &exports {
        if let Some(id) = e.channel["id"].as_str() {
            chan_names.insert(id.into(), e.channel["name"].as_str().unwrap_or(id).into());
        }
        for m in &e.messages {
            for u in
                std::iter::once(&m["author"]).chain(m["mentions"].as_array().into_iter().flatten())
            {
                let Some(id) = u["id"].as_str() else { continue };
                let username = u["name"].as_str().unwrap_or(id).to_string();
                let nick = u["nickname"]
                    .as_str()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(&username)
                    .trim()
                    .to_string();
                people.entry(id.to_string()).or_insert(Person {
                    id: id.to_string(),
                    name: nick,
                    email: None,
                    handle: Some(username),
                });
            }
            let Some(aid) = m["author"]["id"].as_str() else {
                continue;
            };
            for r in m["author"]["roles"].as_array().into_iter().flatten() {
                let Some(rid) = r["id"].as_str() else {
                    continue;
                };
                let role = roles.entry(rid.to_string()).or_insert(SourceRole {
                    id: rid.to_string(),
                    name: r["name"].as_str().unwrap_or(rid).to_string(),
                    color: r["color"].as_str().unwrap_or("").to_string(),
                    position: r["position"].as_i64().unwrap_or(0),
                    members: vec![],
                });
                if !role.members.iter().any(|x| x == aid) {
                    role.members.push(aid.to_string());
                }
            }
        }
    }
    let mut ppl: Vec<Person> = people.into_values().collect();
    ppl.sort_by(|a, b| a.id.cmp(&b.id));
    b.people = ppl;
    let mut rl: Vec<SourceRole> = roles.into_values().collect();
    rl.sort_by(|a, b| b.position.cmp(&a.position).then(a.id.cmp(&b.id)));
    b.roles = rl;

    // Containers: channels, then the parents of threads that came alone.
    let mut category: HashMap<String, String> = HashMap::new();
    for e in exports
        .iter()
        .filter(|e| !is_thread(e.channel["type"].as_str().unwrap_or("")))
    {
        let c = &e.channel;
        let Some(id) = c["id"].as_str() else { continue };
        if b.containers.iter().any(|x| x.id == id) {
            continue;
        }
        let kind = c["type"].as_str().unwrap_or("");
        category.insert(id.into(), c["category"].as_str().unwrap_or("").to_string());
        b.containers.push(Container {
            id: id.into(),
            name: c["name"].as_str().unwrap_or(id).to_string(),
            kind: kind_name(kind).into(),
            topic: c["topic"].as_str().unwrap_or("").to_string(),
        });
    }
    for e in exports
        .iter()
        .filter(|e| is_thread(e.channel["type"].as_str().unwrap_or("")))
    {
        let Some(parent) = e.channel["categoryId"].as_str() else {
            continue;
        };
        if !b.containers.iter().any(|x| x.id == parent) {
            let name = e.channel["category"].as_str().unwrap_or(parent).to_string();
            chan_names.entry(parent.into()).or_insert(name.clone());
            b.containers.push(Container {
                id: parent.into(),
                name,
                kind: "forum".into(),
                topic: String::new(),
            });
        }
    }
    // Two channels of one name: add the category.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for c in &b.containers {
        *seen.entry(c.name.to_lowercase()).or_default() += 1;
    }
    for c in &mut b.containers {
        if seen[&c.name.to_lowercase()] > 1 {
            if let Some(cat) = category.get(&c.id).filter(|x| !x.is_empty()) {
                c.name = format!("{cat} / {}", c.name);
            }
        }
    }

    let names: HashMap<String, String> = b
        .people
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    let role_names: HashMap<String, String> = b
        .roles
        .iter()
        .map(|r| (r.id.clone(), r.name.clone()))
        .collect();
    let cx = Cx {
        names: &names,
        roles: &role_names,
        channels: &chan_names,
        in_export,
    };
    // Where each message went: message id → item index.
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut skipped = 0usize;
    for e in exports
        .iter()
        .filter(|e| !is_thread(e.channel["type"].as_str().unwrap_or("")))
    {
        let Some(cid) = e.channel["id"].as_str() else {
            continue;
        };
        let cname = chan_names.get(cid).cloned().unwrap_or_default();
        for m in &e.messages {
            let Some(mid) = m["id"].as_str() else {
                continue;
            };
            if !kept(m) {
                skipped += 1;
                continue;
            }
            let refd = m["reference"]["messageId"]
                .as_str()
                .filter(|_| {
                    m["reference"]["channelId"]
                        .as_str()
                        .is_none_or(|c| c == cid)
                })
                .and_then(|r| at.get(r).copied());
            match refd {
                Some(i) if m["type"].as_str() == Some("Reply") => {
                    b.items[i].comments.push(comment(&cx, e, cid, m));
                    at.insert(mid.into(), i);
                }
                _ => {
                    let it = item(&cx, e, cid, &cname, m, &b);
                    at.insert(mid.into(), b.items.len());
                    b.items.push(it);
                }
            }
        }
    }
    for e in exports
        .iter()
        .filter(|e| is_thread(e.channel["type"].as_str().unwrap_or("")))
    {
        let Some(tid) = e.channel["id"].as_str() else {
            continue;
        };
        let Some(parent) = e.channel["categoryId"].as_str() else {
            continue;
        };
        let tname = e.channel["name"].as_str().unwrap_or("Thread").to_string();
        let cname = chan_names.get(parent).cloned().unwrap_or_default();
        let msgs: Vec<&Value> = e.messages.iter().filter(|m| kept(m)).collect();
        // Started from a message: its replies go under that message's post.
        let mut target = at.get(tid).copied();
        for m in msgs {
            let Some(mid) = m["id"].as_str() else {
                continue;
            };
            match target {
                Some(i) => b.items[i].comments.push(comment(&cx, e, parent, m)),
                None => {
                    let mut it = item(&cx, e, parent, &cname, m, &b);
                    it.id = format!("{parent}:thread:{tid}");
                    it.title = text::title_of(&tname);
                    it.labels.push(format!("thread:{tname}"));
                    it.url = url(&e.guild, tid, mid);
                    target = Some(b.items.len());
                    b.items.push(it);
                }
            }
        }
    }
    if skipped > 0 {
        b.warnings.push(format!(
            "{skipped} system messages (joins, boosts, pin notices) are left out."
        ));
    }
    for it in &mut b.items {
        it.comments.sort_by_key(|c| c.created);
    }
    b.items.sort_by_key(|i| i.created);
    Ok(b)
}

struct Cx<'a> {
    names: &'a HashMap<String, String>,
    roles: &'a HashMap<String, String>,
    channels: &'a HashMap<String, String>,
    in_export: &'a HashSet<String>,
}

fn kept(m: &Value) -> bool {
    let t = m["type"].as_str().unwrap_or("Default");
    match t {
        "Default" | "Reply" => true,
        _ if SKIP.contains(&t) => false,
        _ => !m["content"].as_str().unwrap_or("").trim().is_empty(),
    }
}

fn url(guild: &str, channel: &str, msg: &str) -> String {
    let g = if guild.is_empty() || guild == "0" {
        "@me"
    } else {
        guild
    };
    if !(g == "@me" || g.bytes().all(|c| c.is_ascii_digit()))
        || !channel.bytes().all(|c| c.is_ascii_digit())
        || !msg.bytes().all(|c| c.is_ascii_digit())
    {
        return String::new();
    }
    format!("https://discord.com/channels/{g}/{channel}/{msg}")
}

/// A message's text as Markdown: mentions as bold names, custom emoji as
/// `:name:`, and no `@` left that would mention someone here.
fn body_of(cx: &Cx, m: &Value) -> String {
    let mut s = m["content"].as_str().unwrap_or("").to_string();
    // Raw forms, in case the export kept them.
    let re = regex::Regex::new(r"<(@!?|@&|#|a?:[A-Za-z0-9_~]+:)(\d+)>").expect("regex");
    s = re
        .replace_all(&s, |c: &regex::Captures| {
            let (k, id) = (&c[1], &c[2]);
            if k.starts_with('@') && k != "@&" {
                format!("**{}**", cx.names.get(id).map_or("someone", String::as_str))
            } else if k == "@&" {
                format!("**{}**", cx.roles.get(id).map_or("a role", String::as_str))
            } else if k == "#" {
                format!("#{}", cx.channels.get(id).map_or("channel", String::as_str))
            } else {
                k.trim_start_matches('a').to_string()
            }
        })
        .into_owned();
    // DiscordChatExporter writes mentions as "@nickname".
    let mut who: Vec<(String, String)> = vec![];
    for u in m["mentions"].as_array().into_iter().flatten() {
        let Some(id) = u["id"].as_str() else { continue };
        let name = cx.names.get(id).cloned().unwrap_or_default();
        for k in [u["nickname"].as_str(), u["name"].as_str()]
            .into_iter()
            .flatten()
        {
            if !k.is_empty() {
                who.push((format!("@{k}"), format!("**{name}**")));
            }
        }
    }
    who.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    for (from, to) in who {
        s = s.replace(&from, &to);
    }
    // Anything else that reads as a mention (@everyone, @here, a name)
    // mustn't reach anyone here: a word joiner after the @.
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        out.push(c);
        if c == '@'
            && !prev.is_some_and(|p| p.is_alphanumeric() || p == '.')
            && it.peek().is_some_and(|n| n.is_ascii_alphanumeric())
        {
            out.push('\u{2060}');
        }
        prev = Some(c);
    }
    out
}

/// Attachments: links on Discord's CDN (without their signature), and
/// files in the export (by path, never fetched).
fn files_of(cx: &Cx, e: &Export, m: &Value) -> (Vec<(String, String)>, Vec<String>) {
    let mut links = vec![];
    let mut local = vec![];
    for a in m["attachments"].as_array().into_iter().flatten() {
        let name = a["fileName"].as_str().unwrap_or("file").to_string();
        let u = a["url"].as_str().unwrap_or("");
        if u.starts_with("https://") {
            let bare = u.split(['?', '#']).next().unwrap_or(u).to_string();
            links.push((name, bare));
        } else if !u.is_empty() && !u.contains("://") {
            let rel = u.replace('\\', "/");
            let path = if e.dir.is_empty() {
                rel.clone()
            } else {
                format!("{}/{rel}", e.dir)
            };
            let decoded = urlencoding_decode(&path);
            if cx.in_export.contains(&path) || cx.in_export.contains(&decoded) {
                local.push(format!("{name} (in the export at `{decoded}`)"));
            } else {
                local.push(format!("{name} (not in the export)"));
            }
        }
    }
    (links, local)
}

fn urlencoding_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn local_text(local: &[String]) -> String {
    if local.is_empty() {
        return String::new();
    }
    let mut t = String::from("\n\n**Files in the export:**");
    for l in local {
        t.push_str(&format!("\n- {l}"));
    }
    t
}

/// Embeds as (label, fact) pairs.
fn embeds(m: &Value) -> Vec<(String, String)> {
    let mut out = vec![];
    for e in m["embeds"].as_array().into_iter().flatten() {
        let title = e["title"].as_str().unwrap_or("").trim();
        let desc = e["description"].as_str().unwrap_or("").trim();
        let link = e["url"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .unwrap_or("");
        let mut parts: Vec<String> = vec![];
        if !title.is_empty() {
            parts.push(title.to_string());
        }
        if !desc.is_empty() {
            let d: String = desc.chars().take(200).collect();
            parts.push(d);
        }
        for f in e["fields"].as_array().into_iter().flatten().take(5) {
            if let (Some(n), Some(v)) = (f["name"].as_str(), f["value"].as_str()) {
                parts.push(format!("{n}: {v}"));
            }
        }
        if !link.is_empty() {
            parts.push(link.to_string());
        }
        if !parts.is_empty() {
            out.push(("Embed".to_string(), parts.join(" — ")));
        }
    }
    out
}

fn reactions(m: &Value) -> Vec<String> {
    m["reactions"]
        .as_array()
        .into_iter()
        .flatten()
        // A server's own emoji (with an id) has no emoji here.
        .filter(|r| r["emoji"]["id"].as_str().is_none_or(|i| i.is_empty()))
        .filter_map(|r| r["emoji"]["name"].as_str().map(str::to_string))
        .collect()
}

fn author(m: &Value) -> String {
    m["author"]["id"]
        .as_str()
        .map(str::to_string)
        .or_else(|| m["author"]["name"].as_str().map(str::to_string))
        .unwrap_or_else(|| "Someone".into())
}

fn item(cx: &Cx, e: &Export, cid: &str, cname: &str, m: &Value, b: &Bundle) -> Item {
    let mid = m["id"].as_str().unwrap_or("");
    let mut body = body_of(cx, m);
    let (files, local) = files_of(cx, e, m);
    body.push_str(&local_text(&local));
    let who = author(m);
    let mut title = text::title_of(&body);
    if title.is_empty() {
        title = format!("{} in #{cname}", b.name_of(&who));
    }
    Item {
        id: format!("{cid}:{mid}"),
        container: cid.to_string(),
        title,
        body,
        author: who,
        created: super::model::time_of(m["timestamp"].as_str().unwrap_or("")),
        url: url(&e.guild, cid, mid),
        reactions: reactions(m),
        files,
        extra: embeds(m),
        pinned: m["isPinned"].as_bool().unwrap_or(false),
        ..Item::default()
    }
}

fn comment(cx: &Cx, e: &Export, cid: &str, m: &Value) -> Comment {
    let mid = m["id"].as_str().unwrap_or("");
    let mut body = body_of(cx, m);
    let (files, local) = files_of(cx, e, m);
    body.push_str(&local_text(&local));
    for (_, x) in embeds(m) {
        body.push_str(&format!("\n\n> {x}"));
    }
    Comment {
        id: format!("{cid}:{mid}"),
        author: author(m),
        created: super::model::time_of(m["timestamp"].as_str().unwrap_or("")),
        body,
        reactions: reactions(m),
        files,
    }
}

/// A DiscordChatExporter export for tests: a server with a text channel,
/// a thread off one of its messages, and a forum post; synthetic.
#[cfg(any(test, debug_assertions))]
pub fn sample_export() -> Vec<u8> {
    use serde_json::json;
    let guild = json!({"id": "900000000000000001", "name": "Makers Guild"});
    let mod_role =
        json!({"id": "910000000000000001", "name": "Moderator", "color": "#ff0000", "position": 3});
    let aiko = json!({"id": "920000000000000001", "name": "aiko", "discriminator": "0000", "nickname": "Aiko", "isBot": false, "roles": [mod_role]});
    let ken = json!({"id": "920000000000000002", "name": "ken", "discriminator": "0000", "nickname": "Ken Ito", "isBot": false, "roles": []});
    let mia = json!({"id": "920000000000000003", "name": "mia", "discriminator": "0000", "nickname": null, "isBot": false, "roles": []});
    let general = json!({
        "guild": guild,
        "channel": {"id": "930000000000000001", "type": "GuildTextChat", "categoryId": "940000000000000001", "category": "Text Channels", "name": "general", "topic": "Say hi"},
        "messages": [
            {"id": "950000000000000001", "type": "GuildMemberJoin", "timestamp": "2023-11-14T22:00:00+00:00", "content": "", "author": ken},
            {"id": "950000000000000002", "type": "Default", "timestamp": "2023-11-14T22:15:00.000+00:00", "isPinned": true,
             "content": "**Launch** plan for @Ken Ito, @everyone look", "author": aiko,
             "mentions": [ken],
             "attachments": [
                {"id": "960000000000000001", "url": "https://cdn.discordapp.com/attachments/1/2/plan.pdf?ex=aa&is=bb&hm=cc", "fileName": "plan.pdf", "fileSizeBytes": 1200},
                {"id": "960000000000000002", "url": "export_Files/photo-1A2B.png", "fileName": "photo.png", "fileSizeBytes": 300}
             ],
             "embeds": [{"title": "Spring launch", "url": "https://example.com/launch", "description": "All the details", "fields": []}],
             "reactions": [{"emoji": {"id": null, "name": "👍", "code": "thumbsup"}, "count": 2},
                           {"emoji": {"id": "970000000000000001", "name": "partyparrot", "code": "partyparrot"}, "count": 1}]},
            {"id": "950000000000000003", "type": "Reply", "timestamp": "2023-11-14T22:20:00+00:00", "content": "Looks good", "author": ken,
             "reference": {"messageId": "950000000000000002", "channelId": "930000000000000001", "guildId": "900000000000000001"}},
            {"id": "950000000000000004", "type": "Default", "timestamp": "2023-11-15T09:00:00+00:00", "content": "Venue is booked 🎉", "author": mia},
            {"id": "950000000000000005", "type": "ThreadCreated", "timestamp": "2023-11-15T09:01:00+00:00", "content": "Started a thread.", "author": mia,
             "reference": {"messageId": null, "channelId": "950000000000000004", "guildId": "900000000000000001"}}
        ]
    });
    let thread = json!({
        "guild": guild,
        "channel": {"id": "950000000000000004", "type": "GuildPublicThread", "categoryId": "930000000000000001", "category": "general", "name": "Venue details", "topic": null},
        "messages": [
            {"id": "980000000000000001", "type": "Default", "timestamp": "2023-11-15T09:05:00+00:00", "content": "Parking is free", "author": aiko}
        ]
    });
    let forum = json!({
        "guild": guild,
        "channel": {"id": "990000000000000001", "type": "GuildPublicThread", "categoryId": "990000000000000000", "category": "help", "name": "How do I export?", "topic": null},
        "messages": [
            {"id": "990000000000000002", "type": "Default", "timestamp": "2023-11-16T10:00:00+00:00", "content": "Which format should I use?", "author": mia},
            {"id": "990000000000000003", "type": "Default", "timestamp": "2023-11-16T10:05:00+00:00", "content": "JSON, with media.", "author": aiko}
        ]
    });
    super::zip::write(&[
        (
            "Makers Guild - general.json",
            general.to_string().as_bytes(),
        ),
        (
            "Makers Guild - general - Venue details.json",
            thread.to_string().as_bytes(),
        ),
        (
            "Makers Guild - help - How do I export.json",
            forum.to_string().as_bytes(),
        ),
        ("export_Files/photo-1A2B.png", b"not really a png"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_threads_forums_and_people() {
        let a = Archive::open(std::io::Cursor::new(sample_export()), Default::default()).unwrap();
        let b = read(a).unwrap();
        assert_eq!(b.scope, "900000000000000001");
        let names: Vec<(&str, &str)> = b
            .containers
            .iter()
            .map(|c| (c.name.as_str(), c.kind.as_str()))
            .collect();
        assert_eq!(names, vec![("general", "channel"), ("help", "forum")]);
        assert_eq!(b.containers[0].topic, "Say hi");
        assert_eq!(b.items.len(), 3, "{:#?}", b.items);
        let launch = &b.items[0];
        assert_eq!(launch.id, "930000000000000001:950000000000000002");
        assert!(
            launch
                .body
                .starts_with("**Launch** plan for **Ken Ito**, @\u{2060}everyone look"),
            "{}",
            launch.body
        );
        assert!(launch
            .body
            .contains("photo.png (in the export at `export_Files/photo-1A2B.png`)"));
        assert_eq!(
            launch.files,
            vec![(
                "plan.pdf".to_string(),
                "https://cdn.discordapp.com/attachments/1/2/plan.pdf".to_string()
            )]
        );
        assert_eq!(launch.reactions, vec!["👍"]);
        assert!(launch.pinned);
        assert_eq!(launch.extra[0].0, "Embed");
        assert!(launch.extra[0]
            .1
            .starts_with("Spring launch — All the details"));
        assert_eq!(
            launch.url,
            "https://discord.com/channels/900000000000000001/930000000000000001/950000000000000002"
        );
        assert_eq!(launch.created, 1_700_000_100_000);
        assert_eq!(launch.comments.len(), 1);
        assert_eq!(launch.comments[0].body, "Looks good");
        // The thread off "Venue is booked" is that post's comments.
        let venue = &b.items[1];
        assert_eq!(venue.body, "Venue is booked 🎉");
        assert_eq!(venue.comments.len(), 1);
        assert_eq!(venue.comments[0].body, "Parking is free");
        // A forum post: titled with the thread, first message the body.
        let help = &b.items[2];
        assert_eq!(help.container, "990000000000000000");
        assert_eq!(help.title, "How do I export?");
        assert_eq!(help.body, "Which format should I use?");
        assert_eq!(help.comments[0].body, "JSON, with media.");
        // People: nickname as name, username as handle.
        let ken = b.person("920000000000000002").unwrap();
        assert_eq!(
            (ken.name.as_str(), ken.handle.as_deref()),
            ("Ken Ito", Some("ken"))
        );
        assert_eq!(b.person("920000000000000003").unwrap().name, "mia");
        assert_eq!(b.roles.len(), 1);
        assert_eq!(b.roles[0].name, "Moderator");
        assert_eq!(b.roles[0].members, vec!["920000000000000001"]);
        assert!(b.warnings.iter().any(|w| w.contains("system messages")));
    }

    #[test]
    fn a_single_json_file_and_not_an_export() {
        let one = serde_json::json!({"guild": {"id": "1"}, "channel": {"id": "2", "type": "GuildTextChat", "name": "x"},
            "messages": [{"id": "3", "type": "Default", "timestamp": "2024-01-01T00:00:00Z", "content": "hi <@4> in <#2>", "author": {"id": "5", "name": "a"}}]});
        let b = read_files(
            vec![("x.json".into(), one.to_string().into_bytes())],
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(b.items[0].body, "hi **someone** in #x");
        assert!(read_files(vec![("x.json".into(), b"{}".to_vec())], &HashSet::new()).is_err());
    }
}
