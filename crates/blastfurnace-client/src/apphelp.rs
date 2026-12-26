// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A Mac app's own help (`apphelp/1`), so an agent can say how something is
//! done in the app and which screen to open, from the text people read.
//!
//! The app (Smithy by default) bundles `Contents/Resources/Help.json`: its
//! topics in English and Japanese, each with the ids of the screens it is
//! about, as in the app's [UI map](crate::uimap). `app_help` finds the
//! topics for a question, a topic by its id, those about a screen, or lists
//! them all.
//!
//! macOS only, and only on the person's own computer. It reads one named
//! file from an app's bundle, which is the same for everyone who has the
//! app, so agents have it without a grant ([`crate::capability`]'s
//! `ReadAppHelp`); a client inside a server refuses it.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use crate::uimap::{self, Host, DEFAULT_APP};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

/// The most topics one search answers with.
const MAX_TOPICS: usize = 10;

/// Answers `app_help` on this Mac.
#[cfg(target_os = "macos")]
pub fn action(r: &Value) -> Result<Value> {
    run(r, &uimap::MacHost)
}

/// Elsewhere there is no app to ask about.
#[cfg(not(target_os = "macos"))]
pub fn action(_r: &Value) -> Result<Value> {
    bail!("invalid: app_help works only on macOS: the help belongs to the Mac app")
}

/// The action, with the machine given.
pub fn run(r: &Value, host: &dyn Host) -> Result<Value> {
    let text = |k: &str| -> Result<Option<&str>> {
        match r.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(Value::String(s)) if s.len() <= 2000 => Ok(Some(s.trim())),
            Some(_) => bail!("invalid: {k} is a short text"),
        }
    };
    let app = text("app")?.unwrap_or(DEFAULT_APP);
    uimap::check_app_id(app)?;
    let (query, topic, screen) = (text("query")?, text("topic")?, text("screen")?);
    let lang = match text("lang")? {
        Some(l @ ("en" | "ja")) => l,
        Some(_) => bail!("invalid: lang is en or ja"),
        None if query.is_some_and(|q| q.chars().any(is_cjk)) => "ja",
        None => "en",
    };
    let limit = match r.get("limit") {
        None | Some(Value::Null) => 3,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=MAX_TOPICS as u64).contains(n))
            .with_context(|| format!("invalid: limit is 1 to {MAX_TOPICS}"))?
            as usize,
    };

    let help = load(app, host)?;
    let topics = help["topics"].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = json!({"app": app, "version": help["version"], "lang": lang});
    let found: Vec<&Value> = if let Some(id) = topic {
        let t = topics
            .iter()
            .find(|t| t["id"] == id)
            .with_context(|| format!("not found: {app}'s help has no topic {id:?}; call app_help without one to list them"))?;
        vec![t]
    } else if let Some(q) = query {
        let near: BTreeSet<&str> = screen
            .map(|s| about(topics, s))
            .unwrap_or_default()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        search(topics, q, &near, limit)
    } else if let Some(s) = screen {
        about(topics, s).into_iter().take(limit).collect()
    } else {
        // The table of contents.
        out["contents"] = topics
            .iter()
            .map(|t| {
                json!({"id": t["id"], "category": t["category"],
                       "title": words(&t["title"], lang), "summary": words(&t["summary"], lang)})
            })
            .collect();
        return Ok(out);
    };
    out["topics"] = found.into_iter().map(|t| answer(t, lang)).collect();
    Ok(out)
}

/// The app's help, checked to be `apphelp/1`.
fn load(app: &str, host: &dyn Host) -> Result<Value> {
    let bundle = uimap::find_bundle(app, host)
        .with_context(|| format!("not found: no app {} on this Mac", uimap::app_label(app)))?;
    let path = bundle.join("Contents/Resources/Help.json");
    if !path.is_file() {
        bail!(
            "not found: {} has no Help.json (a version without built-in help?)",
            uimap::app_label(app)
        );
    }
    let help = uimap::read_json(&path)?;
    if help["format"] != "apphelp/1" || !help["topics"].is_array() {
        bail!("invalid: {} isn't apphelp/1 help", path.display());
    }
    Ok(help)
}

/// One language of a `{en, ja}` text, or English when it has no other.
fn words<'a>(v: &'a Value, lang: &str) -> &'a str {
    v[lang]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| v["en"].as_str())
        .unwrap_or("")
}

/// A topic for an agent: one language, and only what helps it answer.
fn answer(t: &Value, lang: &str) -> Value {
    let mut out = json!({
        "id": t["id"], "category": t["category"],
        "title": words(&t["title"], lang), "summary": words(&t["summary"], lang),
        "body": words(&t["body"], lang),
        "screens": t["screens"], "related": t["related"],
    });
    for k in ["requires", "audience", "not_in", "only_in"] {
        if t[k].is_string() {
            out[k] = t[k].clone();
        }
    }
    out
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

/// Topics that name `screen`, then those that name something on it.
fn about<'a>(topics: &'a [Value], screen: &str) -> Vec<&'a Value> {
    let inside = format!("{screen}.");
    let (mut exact, mut near) = (vec![], vec![]);
    for t in topics {
        if let Some(at) = strings(&t["screens"]).position(|s| s == screen) {
            exact.push((at, t));
        } else if strings(&t["screens"]).any(|s| s.starts_with(&inside)) {
            near.push(t);
        }
    }
    exact.sort_by_key(|(at, _)| *at);
    exact.into_iter().map(|(_, t)| t).chain(near).collect()
}

/// The best matches first. Topics in `near` get a small lift. The app's
/// Help window searches the same way.
fn search<'a>(
    topics: &'a [Value],
    query: &str,
    near: &BTreeSet<&str>,
    limit: usize,
) -> Vec<&'a Value> {
    let asked: BTreeSet<String> = terms(query).into_iter().collect();
    let phrase = query.to_lowercase();
    let index: Vec<HashMap<String, f64>> = topics.iter().map(weights).collect();
    let mut spread: HashMap<&str, usize> = HashMap::new();
    for w in &index {
        for k in w.keys() {
            *spread.entry(k).or_default() += 1;
        }
    }
    let mut scored: Vec<(f64, &Value)> = topics
        .iter()
        .zip(&index)
        .filter_map(|(t, w)| {
            let mut score = 0.0;
            for term in &asked {
                let hit = w.get_key_value(term).map(|(k, v)| (k, *v)).or_else(|| {
                    // A shortened word matches the start of longer ones.
                    (term.chars().count() >= 3)
                        .then(|| {
                            w.iter()
                                .filter(|(k, _)| k.starts_with(term.as_str()))
                                .max_by(|a, b| a.1.total_cmp(b.1))
                        })
                        .flatten()
                        .map(|(k, v)| (k, v * 0.6))
                });
                if let Some((k, weight)) = hit {
                    let seen = spread.get(k.as_str()).copied().unwrap_or(1).max(1);
                    score += weight * (1.0 + topics.len() as f64 / seen as f64).ln();
                }
            }
            if score == 0.0 {
                return None;
            }
            if ["en", "ja"].iter().any(|l| {
                t["title"][*l]
                    .as_str()
                    .is_some_and(|x| x.to_lowercase().contains(&phrase))
            }) {
                score *= 1.5;
            }
            if t["id"].as_str().is_some_and(|id| near.contains(id)) {
                score *= 1.2;
            }
            Some((score, t))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Leave out what only shares a common word or two.
    let least = scored.first().map_or(0.0, |(s, _)| s * 0.12);
    scored
        .into_iter()
        .take(limit)
        .filter(|(s, _)| *s >= least)
        .map(|(_, t)| t)
        .collect()
}

/// Each term in a topic, weighted by where it is.
fn weights(t: &Value) -> HashMap<String, f64> {
    let mut w: HashMap<String, f64> = HashMap::new();
    let mut add = |text: &str, weight: f64| {
        for term in terms(text) {
            let e = w.entry(term).or_default();
            *e = e.max(weight);
        }
    };
    for l in ["en", "ja"] {
        add(t["body"][l].as_str().unwrap_or(""), 1.0);
        add(t["summary"][l].as_str().unwrap_or(""), 3.0);
        add(t["title"][l].as_str().unwrap_or(""), 8.0);
    }
    for k in strings(&t["keywords"]) {
        add(k, 6.0);
    }
    w
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

fn is_hiragana(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{309F}')
}

/// Words that say nothing about what is looked for.
const COMMON: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "does", "for", "from",
    "get", "how", "i", "if", "in", "is", "it", "me", "my", "of", "on", "or", "our", "should", "so",
    "that", "the", "their", "them", "then", "there", "they", "this", "to", "up", "us", "use",
    "want", "we", "what", "when", "where", "which", "who", "why", "will", "with", "you", "your",
    "smithy",
];

/// Lowercased words without the common ones, and pairs of Japanese
/// characters, so no dictionary is needed. Pairs of hiragana are mostly
/// grammar and are left out.
fn terms(text: &str) -> Vec<String> {
    fn end_word(word: &mut String, out: &mut Vec<String>) {
        let long = word.chars().count() > 1 || word.chars().all(|c| c.is_ascii_digit());
        if !word.is_empty() && long && !COMMON.contains(&word.as_str()) {
            out.push(stem(word));
        }
        word.clear();
    }
    fn end_run(run: &mut Vec<char>, out: &mut Vec<String>) {
        if let [one] = run[..] {
            if !is_hiragana(one) {
                out.push(one.to_string());
            }
        }
        for p in run.windows(2) {
            if !(is_hiragana(p[0]) && is_hiragana(p[1])) {
                out.push(p.iter().collect());
            }
        }
        run.clear();
    }
    let (mut out, mut word, mut run) = (vec![], String::new(), vec![]);
    for c in text.to_lowercase().chars() {
        if is_cjk(c) {
            end_word(&mut word, &mut out);
            run.push(c);
        } else if c.is_alphanumeric() {
            end_run(&mut run, &mut out);
            word.push(c);
        } else {
            end_word(&mut word, &mut out);
            end_run(&mut run, &mut out);
        }
    }
    end_word(&mut word, &mut out);
    end_run(&mut run, &mut out);
    out
}

/// "agents" and "agent" are one word, and so are "locking" and "lock".
fn stem(w: &str) -> String {
    if !w.is_ascii() {
        return w.to_string();
    }
    match w {
        _ if w.len() > 4 && w.ends_with("ies") => format!("{}y", &w[..w.len() - 3]),
        _ if w.len() > 5 && w.ends_with("ing") => w[..w.len() - 3].to_string(),
        _ if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") => {
            w[..w.len() - 1].to_string()
        }
        _ => w.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    struct Fake(PathBuf);

    impl Host for Fake {
        fn mdfind(&self, _id: &str) -> Vec<PathBuf> {
            vec![]
        }
        fn app_dirs(&self) -> Vec<PathBuf> {
            vec![self.0.clone()]
        }
        fn home(&self) -> Option<PathBuf> {
            None
        }
        fn open(&self, _bundle_id: &str, _url: &str) -> Result<()> {
            panic!("app_help opens nothing")
        }
    }

    fn install(dir: &Path, help: Option<&str>) {
        let b = dir.join("Smithy.app/Contents");
        std::fs::create_dir_all(b.join("Resources")).unwrap();
        std::fs::write(
            b.join("Info.plist"),
            format!("<plist><dict><key>CFBundleIdentifier</key><string>{DEFAULT_APP}</string></dict></plist>"),
        )
        .unwrap();
        if let Some(h) = help {
            std::fs::write(b.join("Resources/Help.json"), h).unwrap();
        }
    }

    fn topic(id: &str, en: [&str; 3], ja: [&str; 3], keywords: &[&str], screens: &[&str]) -> Value {
        json!({"id": id, "category": "daily", "keywords": keywords, "screens": screens, "related": [],
            "title": {"en": en[0], "ja": ja[0]}, "summary": {"en": en[1], "ja": ja[1]},
            "body": {"en": en[2], "ja": ja[2]}})
    }

    fn help() -> String {
        json!({"format": "apphelp/1", "app": DEFAULT_APP, "version": "1.0", "categories": [], "topics": [
            topic("noise", ["Fewer notifications", "See less for a while.", "Choose a level. Agents fold away."],
                ["通知を減らす", "しばらく静かにします。", "レベルを選びます。"], &["mute", "quiet"], &["app.noise"]),
            topic("agents", ["Give work to an agent", "Mention one.", "It answers in the thread."],
                ["エージェントに頼む", "メンションします。", "スレッドで答えます。"], &["bot", "run"], &["app.floor.start", "app.post"]),
            topic("lock", ["Lock the app", "Touch ID.", "Turn it on in Settings."],
                ["アプリをロックする", "Touch IDを使います。", "設定でオンにします。"], &["passcode"], &["app.settings"]),
        ]})
        .to_string()
    }

    fn ids(v: &Value) -> Vec<&str> {
        v["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn finds_topics_in_both_languages() {
        let t = tempfile::tempdir().unwrap();
        install(t.path(), Some(&help()));
        let h = Fake(t.path().into());
        let ask = |r: Value| run(&r, &h).unwrap();
        let out = ask(json!({"query": "How do I get fewer notifications?"}));
        assert_eq!(ids(&out)[0], "noise");
        assert_eq!(out["lang"], "en");
        assert_eq!(
            out["topics"][0]["body"],
            "Choose a level. Agents fold away."
        );
        // A Japanese question is answered in Japanese.
        let out = ask(json!({"query": "通知が多すぎる"}));
        assert_eq!(ids(&out), ["noise"]);
        assert_eq!(out["topics"][0]["title"], "通知を減らす");
        // Word endings and shortened words.
        assert_eq!(ids(&ask(json!({"query": "locking"}))), ["lock"]);
        assert_eq!(ids(&ask(json!({"query": "notif"}))), ["noise"]);
        assert_eq!(
            ids(&ask(json!({"query": "agents", "limit": 1}))),
            ["agents"]
        );
        assert!(ids(&ask(json!({"query": "how do I"}))).is_empty());
        assert!(ids(&ask(json!({"query": "zeppelin"}))).is_empty());
    }

    #[test]
    fn answers_by_id_by_screen_and_with_the_contents() {
        let t = tempfile::tempdir().unwrap();
        install(t.path(), Some(&help()));
        let h = Fake(t.path().into());
        let out = run(&json!({"topic": "lock", "lang": "ja"}), &h).unwrap();
        assert_eq!(out["topics"][0]["body"], "設定でオンにします。");
        let e = run(&json!({"topic": "nope"}), &h).unwrap_err().to_string();
        assert!(e.starts_with("not found:"), "{e}");
        // A screen, and something on it; not one that only starts alike.
        assert_eq!(
            ids(&run(&json!({"screen": "app.post"}), &h).unwrap()),
            ["agents"]
        );
        assert_eq!(
            ids(&run(&json!({"screen": "app.floor"}), &h).unwrap()),
            ["agents"]
        );
        assert!(ids(&run(&json!({"screen": "app.flo"}), &h).unwrap()).is_empty());
        let out = run(&json!({}), &h).unwrap();
        assert_eq!(out["contents"].as_array().unwrap().len(), 3);
        assert!(out["contents"][0].get("body").is_none());
        for bad in [
            json!({"app": "../x"}),
            json!({"lang": "fr"}),
            json!({"limit": 0}),
            json!({"limit": 11}),
            json!({"query": 7}),
        ] {
            let e = run(&bad, &h).unwrap_err().to_string();
            assert!(e.starts_with("invalid:"), "{bad}: {e}");
        }
    }

    #[test]
    fn says_when_there_is_no_help() {
        let t = tempfile::tempdir().unwrap();
        let h = Fake(t.path().into());
        let e = |h: &Fake| run(&json!({"query": "x1"}), h).unwrap_err().to_string();
        assert!(e(&h).starts_with("not found: no app Smithy"));
        install(t.path(), None);
        assert!(e(&h).contains("has no Help.json"));
        install(t.path(), Some(r#"{"format": "apphelp/2", "topics": []}"#));
        assert!(e(&h).starts_with("invalid:"));
    }

    /// Agents have it without a grant, in one space too; a server's
    /// connectors neither see it nor may call it.
    #[test]
    fn open_to_local_agents_and_closed_inside_a_server() {
        let dir = tempfile::tempdir().unwrap();
        let c = crate::Client::open(&dir.path().join("c"), &[3u8; 32]).unwrap();
        let access = |space: Option<&str>| crate::mcp::Access {
            space: space.map(str::to_string),
            ..Default::default()
        };
        let listed = |space| {
            let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
            let r = crate::mcp::handle(&c, &msg, &access(space)).unwrap();
            let tools = r["result"]["tools"].as_array().unwrap().clone();
            tools.into_iter().find(|t| t["name"] == "app_help")
        };
        assert_eq!(listed(None).unwrap()["annotations"]["readOnlyHint"], true);
        assert!(listed(Some("s_1")).is_some());
        c.set_server_side();
        assert!(listed(None).is_none());
        let e = c
            .call(&json!({"action": "app_help"}))
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("forbidden:"), "{e}");
    }
}
