// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Bot apps and their slash commands (feature `apps.commands`).
//!
//! An app's owner describes it in a **manifest**: its name, how the server
//! reaches it (a signed webhook, or the app polling), and the slash
//! commands it offers, each with typed options. The manifest is plain JSON
//! and has nothing server-specific in it, so the same manifest registers
//! the app on any conforming server (docs/protocol/communities.md, "Apps"). Everything
//! here is pure: servers use it to check manifests and invocations, clients
//! to parse what a person typed and to autocomplete.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// What an install may grant an app in a space. `commands` (receive the
/// space's invocations and answer them) is always granted.
pub const APP_SCOPES: &[&str] = &["commands", "post", "read"];

/// The types a command option may have.
pub const OPTION_TYPES: &[&str] = &["bool", "choice", "file", "int", "number", "string", "user"];

/// Command names the clients and server keep for themselves; an app can't
/// define them.
pub const BUILTIN_COMMANDS: &[&str] = &[
    "apps", "ban", "cancel", "commands", "help", "invite", "join", "leave", "me", "mute", "report",
    "slow", "status", "timeout", "topic", "unban", "unmute",
];

/// Limits on a manifest.
pub const MAX_COMMANDS: usize = 50;
pub const MAX_OPTIONS: usize = 15;
pub const MAX_CHOICES: usize = 25;
/// The longest a string option's value may be.
pub const MAX_STRING: usize = 4000;
/// The most work an app may take at once on a server.
pub const MAX_CONCURRENCY: u32 = 32;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Shown to people: "Kiln".
    pub name: String,
    /// The bot account's handle; the default is made from `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The app directory's category, as communities' (`art`, `gaming`,
    /// `software`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub delivery: Delivery,
    /// How many invocations the app works on at once (1 to 32; default 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
    /// Per-person limits across the server; a space may set its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Quota>,
    /// The scopes the app asks for; an install grants some of them.
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub commands: Vec<Command>,
    /// Reserved for a payment provider's hook; servers ignore it for now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Value>,
    /// What else wakes the app beside its commands: `mention`, someone
    /// @mentions its bot or writes in a direct message with it (feature
    /// `apps.mentions`). Each arrives as an interaction of kind `mention`
    /// with `{text}`, answered like a command. An agent on another
    /// platform (Grok Bot and the like) is an app with this and no
    /// commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
}

/// The events an app may ask for.
pub const APP_EVENTS: &[&str] = &["mention"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    /// `webhook` (the server POSTs each interaction to `url`) or `poll`
    /// (the app long-polls the server: no public address needed).
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_hour: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub options: Vec<CommandOption>,
    /// `space` (in spaces the app is installed in) or `dm` (in a direct
    /// message with the app's bot).
    #[serde(default = "space_scope")]
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u32>,
    /// Credits one run costs (see the credits ledger); 0 or absent is free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<u32>,
}

fn space_scope() -> String {
    "space".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandOption {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<Choice>>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub name: String,
    pub value: Value,
}

/// A command or option name: 1 to 32 of `a`–`z`, `0`–`9`, `_`, `-`,
/// starting with a letter or digit.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n.as_bytes()[0].is_ascii_alphanumeric()
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A handle made from an app's name: "Kiln Bot" → "kiln-bot".
pub fn handle_from_name(name: &str) -> String {
    let mut h = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            h.push(c.to_ascii_lowercase());
        } else if !h.ends_with('-') && !h.is_empty() {
            h.push('-');
        }
    }
    let h: String = h.trim_matches('-').chars().take(30).collect();
    if h.len() < 2 {
        "app".into()
    } else {
        h
    }
}

fn text_ok(t: &str, max: usize) -> bool {
    t.len() <= max && !t.chars().any(|c| c.is_control() && c != '\n')
}

impl Manifest {
    /// Reads a manifest; unknown members are ignored, so a manifest written
    /// for a newer server still registers on an older one.
    pub fn from_json(v: &Value) -> Result<Manifest> {
        let m: Manifest = serde_json::from_value(v.clone())
            .map_err(|e| anyhow::anyhow!("invalid: manifest: {e}"))?;
        m.validate()?;
        Ok(m)
    }

    /// The handle the bot account gets.
    pub fn bot_handle(&self) -> String {
        self.handle
            .clone()
            .unwrap_or_else(|| handle_from_name(&self.name))
    }

    pub fn concurrency(&self) -> u32 {
        self.concurrency.unwrap_or(1).clamp(1, MAX_CONCURRENCY)
    }

    /// Every rule a conforming server checks before it takes a manifest.
    pub fn validate(&self) -> Result<()> {
        let name = self.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 60 && text_ok(name, 200),
            "invalid: manifest: name is 1 to 60 characters"
        );
        ensure!(
            text_ok(&self.description, 1000),
            "invalid: manifest: description is at most 1000 bytes"
        );
        if let Some(h) = &self.handle {
            ensure!(
                h.len() >= 2
                    && h.len() <= 40
                    && h.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || matches!(b, b'.' | b'_' | b'-')),
                "invalid: manifest: handle is 2 to 40 of a-z, 0-9, '.', '_', '-'"
            );
        }
        if let Some(u) = &self.homepage {
            ensure!(
                u.starts_with("https://") && u.len() <= 500,
                "invalid: manifest: homepage is an https:// address"
            );
        }
        match self.delivery.mode.as_str() {
            "webhook" => {
                let u = self.delivery.url.as_deref().unwrap_or("");
                ensure!(
                    (u.starts_with("https://") || u.starts_with("http://")) && u.len() <= 500,
                    "invalid: manifest: a webhook app gives delivery.url, an https:// address"
                );
            }
            "poll" => ensure!(
                self.delivery.url.is_none(),
                "invalid: manifest: a poll app has no delivery.url"
            ),
            m => bail!("invalid: manifest: delivery.mode is webhook or poll, not {m:?}"),
        }
        if let Some(c) = self.concurrency {
            ensure!(
                (1..=MAX_CONCURRENCY).contains(&c),
                "invalid: manifest: concurrency is 1 to {MAX_CONCURRENCY}"
            );
        }
        for s in &self.scopes {
            ensure!(
                APP_SCOPES.contains(&s.as_str()),
                "invalid: manifest: no scope {s:?}; scopes are {}",
                APP_SCOPES.join(", ")
            );
        }
        for e in &self.events {
            ensure!(
                APP_EVENTS.contains(&e.as_str()),
                "invalid: manifest: no event {e:?}; events are {}",
                APP_EVENTS.join(", ")
            );
        }
        ensure!(
            self.commands.len() <= MAX_COMMANDS,
            "invalid: manifest: at most {MAX_COMMANDS} commands"
        );
        let mut seen = std::collections::HashSet::new();
        for c in &self.commands {
            c.validate()?;
            ensure!(
                seen.insert(c.name.as_str()),
                "invalid: manifest: /{} is defined twice",
                c.name
            );
        }
        Ok(())
    }

    /// SHA-256 of the manifest's canonical JSON, hex: the same manifest has
    /// the same digest on every server.
    pub fn digest(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or(Value::Null);
        hex::encode(Sha256::digest(crate::canonical::to_vec(&v)))
    }

    pub fn command(&self, name: &str) -> Option<&Command> {
        self.commands.iter().find(|c| c.name == name)
    }
}

impl Command {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_name(&self.name),
            "invalid: manifest: command name {:?} must be 1 to 32 of a-z, 0-9, '_', '-'",
            self.name
        );
        ensure!(
            !BUILTIN_COMMANDS.contains(&self.name.as_str()),
            "invalid: manifest: /{} is a built-in command",
            self.name
        );
        ensure!(
            text_ok(&self.description, 200),
            "invalid: manifest: /{}: description is at most 200 bytes",
            self.name
        );
        ensure!(
            matches!(self.scope.as_str(), "space" | "dm"),
            "invalid: manifest: /{}: scope is space or dm",
            self.name
        );
        if let Some(c) = self.cooldown_secs {
            ensure!(
                c <= 86_400,
                "invalid: manifest: /{}: cooldown_secs is at most a day",
                self.name
            );
        }
        if let Some(c) = self.cost {
            ensure!(
                c <= 1_000_000,
                "invalid: manifest: /{}: cost is at most 1000000",
                self.name
            );
        }
        ensure!(
            self.options.len() <= MAX_OPTIONS,
            "invalid: manifest: /{}: at most {MAX_OPTIONS} options",
            self.name
        );
        let mut seen = std::collections::HashSet::new();
        let mut optional = false;
        for o in &self.options {
            ensure!(
                valid_name(&o.name),
                "invalid: manifest: /{}: option name {:?} must be 1 to 32 of a-z, 0-9, '_', '-'",
                self.name,
                o.name
            );
            ensure!(
                seen.insert(o.name.as_str()),
                "invalid: manifest: /{}: option {} is defined twice",
                self.name,
                o.name
            );
            ensure!(
                OPTION_TYPES.contains(&o.kind.as_str()),
                "invalid: manifest: /{} {}: type is one of {}",
                self.name,
                o.name,
                OPTION_TYPES.join(", ")
            );
            ensure!(
                text_ok(&o.description, 200),
                "invalid: manifest: /{} {}: description is at most 200 bytes",
                self.name,
                o.name
            );
            // Required options first, so positional text binds sensibly.
            ensure!(
                !(o.required && optional),
                "invalid: manifest: /{}: required options come before optional ones",
                self.name
            );
            optional |= !o.required;
            match (&o.choices, o.kind.as_str()) {
                (None, "choice") => bail!(
                    "invalid: manifest: /{} {}: a choice option lists its choices",
                    self.name,
                    o.name
                ),
                (Some(cs), k) => {
                    ensure!(
                        matches!(k, "choice" | "string" | "int" | "number"),
                        "invalid: manifest: /{} {}: only choice, string, int and number options have choices",
                        self.name,
                        o.name
                    );
                    ensure!(
                        !cs.is_empty() && cs.len() <= MAX_CHOICES,
                        "invalid: manifest: /{} {}: 1 to {MAX_CHOICES} choices",
                        self.name,
                        o.name
                    );
                    for c in cs {
                        ensure!(
                            !c.name.trim().is_empty() && text_ok(&c.name, 100),
                            "invalid: manifest: /{} {}: a choice's name is 1 to 100 bytes",
                            self.name,
                            o.name
                        );
                        let fits = match k {
                            "int" => c.value.is_i64(),
                            "number" => c.value.is_number(),
                            _ => c.value.as_str().is_some_and(|s| text_ok(s, 100)),
                        };
                        ensure!(
                            fits,
                            "invalid: manifest: /{} {}: choice {:?} has a value of the wrong type",
                            self.name,
                            o.name,
                            c.name
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The options a person gave, checked against this command and put in
    /// their types. `given` is an object (`{"prompt": "a cat"}`) or a list
    /// of `[name or null, text]` pairs from [`parse_text`]. `user` options
    /// stay as the handle or id given and `file` options as the `f_` id:
    /// the server resolves those.
    pub fn bind(&self, given: &Value) -> Result<Map<String, Value>> {
        let mut raw: Vec<(String, Value)> = vec![];
        match given {
            Value::Null => {}
            Value::Object(m) => {
                for (k, v) in m {
                    raw.push((k.clone(), v.clone()));
                }
            }
            Value::Array(pairs) => {
                let mut positional = self.options.iter();
                for p in pairs {
                    let text = p[1].as_str().unwrap_or("").to_string();
                    let name = match p[0].as_str() {
                        Some(n) => n.to_string(),
                        None => {
                            // The next option not already named.
                            let taken: Vec<String> = raw.iter().map(|(k, _)| k.clone()).collect();
                            let o = positional
                                .by_ref()
                                .find(|o| !taken.contains(&o.name))
                                .with_context(|| {
                                    format!("invalid: /{} takes no more options", self.name)
                                })?;
                            o.name.clone()
                        }
                    };
                    raw.push((name, json!(text)));
                }
            }
            _ => bail!("invalid: options are an object"),
        }
        let mut out = Map::new();
        for (k, v) in raw {
            let o = self
                .options
                .iter()
                .find(|o| o.name == k)
                .with_context(|| format!("invalid: /{} has no option {k}", self.name))?;
            ensure!(!out.contains_key(&k), "invalid: option {k} is given twice");
            if v.is_null() {
                continue;
            }
            out.insert(k.clone(), o.coerce(&v)?);
        }
        for o in &self.options {
            ensure!(
                !o.required || out.contains_key(&o.name),
                "invalid: /{} needs {}",
                self.name,
                o.name
            );
        }
        Ok(out)
    }
}

impl CommandOption {
    fn coerce(&self, v: &Value) -> Result<Value> {
        let n = &self.name;
        let text = v.as_str().map(str::trim);
        let out = match self.kind.as_str() {
            "string" | "user" | "file" | "choice" => {
                let t = match (text, v) {
                    (Some(t), _) => t.to_string(),
                    (None, Value::Number(x)) if self.kind == "choice" => x.to_string(),
                    _ => bail!("invalid: {n} is text"),
                };
                ensure!(
                    t.len() <= MAX_STRING && !t.chars().any(|c| c.is_control() && c != '\n'),
                    "invalid: {n} is too long or has control characters"
                );
                ensure!(!t.is_empty(), "invalid: {n} is empty");
                if self.kind == "user" {
                    json!(t.trim_start_matches('@'))
                } else if self.kind == "file" {
                    ensure!(
                        t.starts_with("f_"),
                        "invalid: {n} is an uploaded file's f_ id"
                    );
                    json!(t)
                } else {
                    json!(t)
                }
            }
            "int" => match (v.as_i64(), text.and_then(|t| t.parse::<i64>().ok())) {
                (Some(i), _) | (None, Some(i)) => json!(i),
                _ => bail!("invalid: {n} is a whole number"),
            },
            "number" => match (v.as_f64(), text.and_then(|t| t.parse::<f64>().ok())) {
                (Some(x), _) | (None, Some(x)) if x.is_finite() => json!(x),
                _ => bail!("invalid: {n} is a number"),
            },
            "bool" => match (v.as_bool(), text) {
                (Some(b), _) => json!(b),
                (None, Some("true" | "yes" | "on" | "1")) => json!(true),
                (None, Some("false" | "no" | "off" | "0")) => json!(false),
                _ => bail!("invalid: {n} is true or false"),
            },
            k => bail!("invalid: {n} has an unknown type {k}"),
        };
        if let Some(cs) = &self.choices {
            // A choice may be given by its value or its name.
            let hit = cs.iter().find(|c| {
                c.value == out
                    || c.value.as_f64().is_some() && c.value.as_f64() == out.as_f64()
                    || out
                        .as_str()
                        .is_some_and(|t| t.eq_ignore_ascii_case(&c.name))
            });
            let c = hit.with_context(|| {
                format!(
                    "invalid: {n} is one of {}",
                    cs.iter()
                        .map(|c| c.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            return Ok(c.value.clone());
        }
        Ok(out)
    }
}

/// What a person typed: `/imagine a red kiln`, `/kiln:imagine prompt:"a red
/// kiln" count:2`. Answers the command, the app handle if one was given
/// (`kiln:`), and `[name or null, text]` pairs for [`Command::bind`]. Text
/// after the last named option, or all of it when none is named, is one
/// value: the command's next option.
pub fn parse_text(text: &str) -> Result<(String, Option<String>, Value)> {
    let t = text.trim();
    let rest = t
        .strip_prefix('/')
        .context("invalid: a command starts with /")?;
    let (head, args) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    let (app, name) = match head.split_once(':') {
        Some((a, n)) => (Some(a.to_ascii_lowercase()), n.to_ascii_lowercase()),
        None => (None, head.to_ascii_lowercase()),
    };
    ensure!(valid_name(&name), "invalid: no command /{head}");
    let mut pairs: Vec<Value> = vec![];
    let mut s = args;
    while !s.is_empty() {
        // name:value or name:"quoted value"
        let named = s
            .find(':')
            .filter(|&i| i > 0 && valid_name(&s[..i]) && !s[..i].contains(char::is_whitespace));
        match named {
            Some(i) => {
                let key = &s[..i];
                let after = &s[i + 1..];
                let (val, next) = if let Some(q) = after.strip_prefix('"') {
                    let end = q.find('"').context("invalid: a quote isn't closed")?;
                    (q[..end].to_string(), q[end + 1..].trim_start())
                } else {
                    // Up to the next name: (or the end).
                    let mut end = after.len();
                    let mut idx = 0;
                    for w in after.split_whitespace() {
                        let at = after[idx..].find(w).map(|p| p + idx).unwrap_or(idx);
                        if at > 0 && w.find(':').is_some_and(|c| c > 0 && valid_name(&w[..c])) {
                            end = at;
                            break;
                        }
                        idx = at + w.len();
                    }
                    (after[..end].trim().to_string(), after[end..].trim_start())
                };
                pairs.push(json!([key, val]));
                s = next;
            }
            None => {
                // Positional text, up to the first name: (or the end).
                let mut end = s.len();
                let mut idx = 0;
                for w in s.split_whitespace() {
                    let at = s[idx..].find(w).map(|p| p + idx).unwrap_or(idx);
                    if at > 0 && w.find(':').is_some_and(|c| c > 0 && valid_name(&w[..c])) {
                        end = at;
                        break;
                    }
                    idx = at + w.len();
                }
                pairs.push(json!([Value::Null, s[..end].trim()]));
                s = s[end..].trim_start();
            }
        }
    }
    Ok((name, app, Value::Array(pairs)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kiln() -> Value {
        json!({
            "name": "Kiln",
            "description": "Pictures from words",
            "delivery": {"mode": "poll"},
            "concurrency": 2,
            "scopes": ["commands", "read"],
            "commands": [{
                "name": "imagine", "description": "Make a picture",
                "options": [
                    {"name": "prompt", "type": "string", "required": true},
                    {"name": "count", "type": "int"},
                    {"name": "style", "type": "choice", "choices": [{"name": "Raw", "value": "raw"}, {"name": "Soft", "value": "soft"}]},
                    {"name": "hd", "type": "bool"},
                    {"name": "for", "type": "user"}
                ],
                "cooldown_secs": 5, "cost": 2
            }]
        })
    }

    #[test]
    fn manifests_check_names_types_and_builtins() {
        let m = Manifest::from_json(&kiln()).unwrap();
        assert_eq!(m.bot_handle(), "kiln");
        assert_eq!(m.concurrency(), 2);
        assert_eq!(m.digest(), Manifest::from_json(&kiln()).unwrap().digest());
        let mut bad = kiln();
        bad["commands"][0]["name"] = json!("Imagine");
        assert!(Manifest::from_json(&bad).is_err());
        bad["commands"][0]["name"] = json!("help");
        let e = Manifest::from_json(&bad).unwrap_err().to_string();
        assert!(e.contains("built-in"), "{e}");
        bad["commands"][0]["name"] = json!("a".repeat(33));
        assert!(Manifest::from_json(&bad).is_err());
        let mut bad = kiln();
        bad["commands"][0]["options"][1]["type"] = json!("date");
        assert!(Manifest::from_json(&bad).is_err());
        let mut bad = kiln();
        bad["commands"][0]["options"][2]["choices"] = Value::Null;
        assert!(Manifest::from_json(&bad).is_err());
        let mut bad = kiln();
        bad["delivery"] = json!({"mode": "webhook"});
        assert!(Manifest::from_json(&bad).is_err());
        let mut bad = kiln();
        bad["scopes"] = json!(["admin"]);
        assert!(Manifest::from_json(&bad).is_err());
        // Unknown members are ignored: newer manifests register on older servers.
        let mut newer = kiln();
        newer["icons"] = json!({"64": "https://example.com/i.png"});
        assert!(Manifest::from_json(&newer).is_ok());
        assert_eq!(handle_from_name("Kiln Bot!"), "kiln-bot");
    }

    #[test]
    fn typed_text_binds_to_options() {
        let m = Manifest::from_json(&kiln()).unwrap();
        let c = m.command("imagine").unwrap();
        let (name, app, pairs) = parse_text("/imagine a red kiln at dusk").unwrap();
        assert_eq!((name.as_str(), app), ("imagine", None));
        let o = c.bind(&pairs).unwrap();
        assert_eq!(o["prompt"], "a red kiln at dusk");
        let (_, app, pairs) =
            parse_text("/kiln:imagine prompt:\"a cat: grey\" count:2 style:soft hd:yes for:@mia")
                .unwrap();
        assert_eq!(app.as_deref(), Some("kiln"));
        let o = c.bind(&pairs).unwrap();
        assert_eq!(o["prompt"], "a cat: grey");
        assert_eq!(o["count"], 2);
        assert_eq!(o["style"], "soft");
        assert_eq!(o["hd"], true);
        assert_eq!(o["for"], "mia");
        let (_, _, pairs) = parse_text("/imagine prompt:big kiln count:3").unwrap();
        let o = c.bind(&pairs).unwrap();
        assert_eq!(o["prompt"], "big kiln");
        assert_eq!(o["count"], 3);
        // Server-side checks: types, choices, required, unknown names.
        assert!(c.bind(&json!({"count": 2})).is_err());
        assert!(c.bind(&json!({"prompt": "x", "count": "two"})).is_err());
        assert!(c.bind(&json!({"prompt": "x", "style": "loud"})).is_err());
        assert!(c.bind(&json!({"prompt": "x", "size": 3})).is_err());
        assert_eq!(
            c.bind(&json!({"prompt": "x", "style": "Raw"})).unwrap()["style"],
            "raw"
        );
        assert!(parse_text("imagine").is_err());
    }
}
