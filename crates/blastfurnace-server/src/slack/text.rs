// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slack's mrkdwn to Markdown and back, and the small things that go with
//! it: titles, permalinks and reaction names.

use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

/// A Slack user as text: `@handle` when the person linked their account
/// (so the mention reaches them), otherwise their name in bold.
pub fn person(names: &HashMap<String, (String, Option<String>)>, user: &str) -> String {
    match names.get(user) {
        Some((_, Some(handle))) => format!("@{handle}"),
        Some((name, None)) => format!("**{name}**"),
        None => format!("**{user}**"),
    }
}

/// The user ids mentioned in Slack text (`<@U123>`).
pub fn mentioned(text: &str) -> Vec<String> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<@([UW][A-Z0-9]+)(?:\|[^>]*)?>").expect("regex"));
    let mut out: Vec<String> = RE.captures_iter(text).map(|c| c[1].to_string()).collect();
    out.dedup();
    out
}

/// Slack's mrkdwn as Markdown. `names` maps user ids to (name, handle).
pub fn from_slack(text: &str, names: &HashMap<String, (String, Option<String>)>) -> String {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<([^<>\n]+)>").expect("regex"));
    static BOLD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(^|[\s(_~])\*([^*\n]*[^*\s\n])\*($|[\s.,;:!?)_~])").expect("regex")
    });
    static STRIKE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(^|[\s(_*])~([^~\n]*[^~\s\n])~($|[\s.,;:!?)_*])").expect("regex")
    });
    let linked = TOKEN.replace_all(text, |c: &regex::Captures| {
        let inner = &c[1];
        let (target, label) = match inner.split_once('|') {
            Some((t, l)) => (t, Some(l)),
            None => (inner, None),
        };
        if let Some(u) = target.strip_prefix('@') {
            person(names, u)
        } else if let Some(ch) = target.strip_prefix('#') {
            format!("#{}", label.unwrap_or(ch))
        } else if let Some(special) = target.strip_prefix('!') {
            match special.split('^').next().unwrap_or("") {
                "here" | "channel" | "everyone" => {
                    format!("**{}**", special.split('^').next().unwrap_or(""))
                }
                _ => label.unwrap_or(special).to_string(),
            }
        } else if let Some(addr) = target.strip_prefix("mailto:") {
            label.unwrap_or(addr).to_string()
        } else if target.starts_with("http://") || target.starts_with("https://") {
            match label {
                Some(l) if l != target => format!("[{l}]({target})"),
                _ => target.to_string(),
            }
        } else {
            c[0].to_string()
        }
    });
    // Code is left alone; bold and strikethrough elsewhere.
    let mut out = String::new();
    for (i, part) in linked.split("```").enumerate() {
        if i > 0 {
            out.push_str("```");
        }
        if i % 2 == 1 {
            out.push_str(part);
            continue;
        }
        // Twice: neighbours share the space between them.
        let b = BOLD.replace_all(part, "$1**$2**$3");
        let b = BOLD.replace_all(&b, "$1**$2**$3");
        let b = STRIKE.replace_all(&b, "$1~~$2~~$3");
        out.push_str(&STRIKE.replace_all(&b, "$1~~$2~~$3"));
    }
    unescape(&out)
}

fn unescape(t: &str) -> String {
    t.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Markdown as Slack's mrkdwn. `handles` maps Blastfurnace handles to the
/// Slack user ids linked to them, so a mention reaches the person in Slack.
pub fn to_slack(md: &str, handles: &HashMap<String, String>) -> String {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[([^\]\n]+)\]\((https?://[^)\s]+)\)").expect("regex"));
    static BOLD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\*\*([^*\n]+)\*\*").expect("regex"));
    static STRIKE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"~~([^~\n]+)~~").expect("regex"));
    static HEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^#{1,6}\s+(.+)$").expect("regex"));
    static MENTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(^|[^\w@])@([a-z0-9][a-z0-9_.-]*)").expect("regex"));
    let mut out = String::new();
    for (i, part) in md.split("```").enumerate() {
        if i > 0 {
            out.push_str("```");
        }
        let esc = part
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        if i % 2 == 1 {
            out.push_str(&esc);
            continue;
        }
        let t = LINK.replace_all(&esc, "<$2|$1>");
        let t = BOLD.replace_all(&t, "*$1*");
        let t = STRIKE.replace_all(&t, "~$1~");
        let t = HEAD.replace_all(&t, "*$1*");
        let t = MENTION.replace_all(&t, |c: &regex::Captures| {
            match handles.get(&c[2].to_ascii_lowercase()) {
                Some(u) => format!("{}<@{u}>", &c[1]),
                None => c[0].to_string(),
            }
        });
        out.push_str(&t);
    }
    out
}

/// A post title from a message: its first line, without markup, short.
pub fn title_of(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches(['#', '>', '*', '-', ' '])
                .replace("**", "")
                .replace('`', "")
        })
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default();
    let line = line.trim();
    if line.chars().count() <= 80 {
        return line.to_string();
    }
    let cut: String = line.chars().take(77).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > 40 => cut[..i].to_string(),
        _ => cut,
    };
    format!("{}…", cut.trim_end())
}

/// The web address of a message, from the workspace's address
/// (`https://acme.slack.com/`).
pub fn permalink(team_url: &str, channel: &str, ts: &str, thread: Option<&str>) -> String {
    if !team_url.starts_with("https://") {
        return String::new();
    }
    let base = format!(
        "{}/archives/{channel}/p{}",
        team_url.trim_end_matches('/'),
        ts.replace('.', "")
    );
    match thread {
        Some(t) if t != ts => format!("{base}?thread_ts={t}&cid={channel}"),
        _ => base,
    }
}

/// A Slack reaction name as an emoji, for the common ones; skin tones are
/// dropped. Others aren't mirrored.
pub fn emoji(name: &str) -> Option<&'static str> {
    let base = name.split("::").next().unwrap_or(name);
    Some(match base {
        "+1" | "thumbsup" => "👍",
        "-1" | "thumbsdown" => "👎",
        "heart" => "❤️",
        "tada" => "🎉",
        "white_check_mark" => "✅",
        "heavy_check_mark" => "✔️",
        "eyes" => "👀",
        "joy" => "😂",
        "smile" | "slightly_smiling_face" => "🙂",
        "laughing" => "😆",
        "fire" => "🔥",
        "rocket" => "🚀",
        "pray" => "🙏",
        "raised_hands" => "🙌",
        "clap" => "👏",
        "100" => "💯",
        "thinking_face" => "🤔",
        "x" => "❌",
        "warning" => "⚠️",
        "wave" => "👋",
        "ok_hand" => "👌",
        "muscle" => "💪",
        "star" => "⭐",
        "bulb" => "💡",
        "sob" => "😭",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_text_becomes_markdown() {
        let mut names = HashMap::new();
        names.insert(
            "U1".to_string(),
            ("Ken".to_string(), Some("ken".to_string())),
        );
        names.insert("U2".to_string(), ("Mia Wong".to_string(), None));
        let md = from_slack(
            "Hi <@U1> and <@U2|mia>, see <https://x.test/a?b=1&amp;c=2|the plan> in <#C9|general> *now* ~not~ &lt;3 <!here>\n```*raw*```",
            &names,
        );
        assert_eq!(
            md,
            "Hi @ken and **Mia Wong**, see [the plan](https://x.test/a?b=1&c=2) in #general **now** ~~not~~ <3 **here**\n```*raw*```"
        );
        assert_eq!(mentioned("<@U1> <@W2|x>"), ["U1", "W2"]);
        assert_eq!(from_slack("<https://a.test>", &names), "https://a.test");
    }

    #[test]
    fn markdown_becomes_slack_text() {
        let mut h = HashMap::new();
        h.insert("ken".to_string(), "U1".to_string());
        assert_eq!(
            to_slack(
                "# Plan\n**Ship** it, @ken & @aiko: [doc](https://d.test/x) ~~old~~ <b>",
                &h
            ),
            "*Plan*\n*Ship* it, <@U1> &amp; @aiko: <https://d.test/x|doc> ~old~ &lt;b&gt;"
        );
        assert_eq!(to_slack("```a <b>```", &h), "```a &lt;b&gt;```");
    }

    #[test]
    fn titles_links_and_emoji() {
        assert_eq!(title_of("\n## **Deploy** today?\nmore"), "Deploy today?");
        let long = "word ".repeat(40);
        let t = title_of(&long);
        assert!(t.ends_with('…') && t.chars().count() <= 80, "{t}");
        assert_eq!(
            permalink("https://acme.slack.com/", "C1", "1700000000.000100", None),
            "https://acme.slack.com/archives/C1/p1700000000000100"
        );
        assert_eq!(
            permalink("https://acme.slack.com/", "C1", "2.0", Some("1.0")),
            "https://acme.slack.com/archives/C1/p20?thread_ts=1.0&cid=C1"
        );
        assert_eq!(permalink("javascript:x", "C1", "1.0", None), "");
        assert_eq!(emoji("thumbsup::skin-tone-3"), Some("👍"));
        assert_eq!(emoji("partyparrot"), None);
    }
}
