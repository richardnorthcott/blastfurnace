// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Text helpers shared by the engine and the clients: mentions and code blocks.

use serde::Serialize;

/// Whether an `@` straight after this character is inside a word, as in an
/// email address, so that it names nobody. Japanese, Chinese, Korean, Thai
/// and the like put no space before a name ("明日@aikoに"), so a letter of
/// theirs doesn't count.
pub fn joins_at(before: char) -> bool {
    before.is_alphanumeric()
        && !matches!(u32::from(before),
            0x0E00..=0x0EFF // Thai, Lao
            | 0x1000..=0x109F // Burmese
            | 0x1100..=0x11FF // Hangul letters
            | 0x1780..=0x17FF // Khmer
            | 0x2E80..=0x9FFF // Han, kana, Hangul letters and what goes with them
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF // Hangul
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFFDC // half-width kana and Hangul
            | 0x20000..=0x3FFFF)
}

/// Handles mentioned with `@handle` (letters, digits, `.`, `_`, `-`), lowercased,
/// without duplicates, in order of first appearance. An `@` inside a word
/// (an email address) is not a mention, and code and quoted lines (`> `,
/// such as mail being passed on) are skipped: quoting someone doesn't
/// call anyone.
pub fn mentions(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut in_fence = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || line.trim_start().starts_with('>') {
            continue;
        }
        let mut in_code = false;
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '`' {
                in_code = !in_code;
            } else if c == '@'
                && !in_code
                && (i == 0 || !(joins_at(chars[i - 1]) || chars[i - 1] == '.'))
            {
                let mut j = i + 1;
                while j < chars.len()
                    && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '.' | '_' | '-'))
                {
                    j += 1;
                }
                let h: String = chars[i + 1..j]
                    .iter()
                    .collect::<String>()
                    .trim_end_matches('.')
                    .to_lowercase();
                if !h.is_empty() && seen.insert(h.clone()) {
                    out.push(h);
                }
                i = j;
                continue;
            }
            i += 1;
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeBlock {
    pub index: u32,
    pub lang: String,
    pub code: String,
    pub lines: u32,
    /// A unified diff (```diff, or content that looks like `git diff`).
    pub diff: bool,
    /// Over 20 lines: shown folded to a preview.
    pub fold: bool,
}

/// Fenced code blocks in a Markdown body.
pub fn code_blocks(body: &str) -> Vec<CodeBlock> {
    let mut out = Vec::new();
    let mut cur: Option<(String, String, String)> = None; // fence, lang, code
    for line in body.split_inclusive('\n') {
        let t = line.trim_start();
        match &mut cur {
            None => {
                if let Some(rest) = t
                    .strip_prefix("```")
                    .map(|r| ("```", r))
                    .or_else(|| t.strip_prefix("~~~").map(|r| ("~~~", r)))
                {
                    let lang = rest
                        .1
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_lowercase();
                    cur = Some((rest.0.to_string(), lang, String::new()));
                }
            }
            Some((fence, lang, code)) => {
                if t.trim_end() == fence.as_str() {
                    let code = std::mem::take(code);
                    let lang = std::mem::take(lang);
                    out.push(make_block(out.len() as u32, lang, code));
                    cur = None;
                } else {
                    code.push_str(line);
                }
            }
        }
    }
    if let Some((_, lang, code)) = cur {
        out.push(make_block(out.len() as u32, lang, code));
    }
    out
}

fn make_block(index: u32, lang: String, code: String) -> CodeBlock {
    let code = code.strip_suffix('\n').map(str::to_string).unwrap_or(code);
    let lines = if code.is_empty() {
        0
    } else {
        code.lines().count() as u32
    };
    let diff = lang == "diff" || lang == "patch" || looks_like_diff(&code);
    let lang = if lang.is_empty() {
        guess_lang(&code).to_string()
    } else {
        lang
    };
    CodeBlock {
        index,
        fold: lines > 20,
        lang,
        code,
        lines,
        diff,
    }
}

pub fn looks_like_diff(code: &str) -> bool {
    let mut lines = code.lines();
    let first = lines.next().unwrap_or("");
    if first.starts_with("diff --git ") || (first.starts_with("--- ") && code.contains("\n+++ ")) {
        return true;
    }
    code.contains("\n@@ ")
        && code
            .lines()
            .filter(|l| l.starts_with('+') || l.starts_with('-'))
            .count()
            >= 2
}

/// A rough guess at the language of an unlabeled block.
pub fn guess_lang(code: &str) -> &'static str {
    let c = code.trim_start();
    if c.starts_with("#!/bin/") || c.starts_with("$ ") {
        "sh"
    } else if c.contains("fn ") && (c.contains("let ") || c.contains("->")) {
        "rust"
    } else if c.contains("func ") && (c.contains("let ") || c.contains("var ")) {
        "swift"
    } else if c.contains("def ") && c.contains(':') {
        "python"
    } else if c.starts_with('{') || c.starts_with('[') {
        "json"
    } else if c.to_uppercase().starts_with("SELECT ") {
        "sql"
    } else {
        ""
    }
}

/// One line of a rendered diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    /// `add`, `del`, `ctx`, `hunk` or `file`.
    pub kind: &'static str,
    pub text: String,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
}

pub fn parse_diff(code: &str) -> Vec<DiffLine> {
    let (mut old, mut new) = (0u32, 0u32);
    let mut out = Vec::new();
    for l in code.lines() {
        if l.starts_with("diff --git")
            || l.starts_with("+++ ")
            || l.starts_with("--- ")
            || l.starts_with("index ")
        {
            out.push(DiffLine {
                kind: "file",
                text: l.to_string(),
                old_no: None,
                new_no: None,
            });
        } else if l.starts_with("@@") {
            // @@ -a,b +c,d @@
            let parts: Vec<&str> = l.split_whitespace().collect();
            let num = |p: Option<&&str>| {
                p.and_then(|s| s[1..].split(',').next()?.parse::<u32>().ok())
                    .unwrap_or(1)
            };
            old = num(parts.get(1));
            new = num(parts.get(2));
            out.push(DiffLine {
                kind: "hunk",
                text: l.to_string(),
                old_no: None,
                new_no: None,
            });
        } else if let Some(t) = l.strip_prefix('+') {
            out.push(DiffLine {
                kind: "add",
                text: t.to_string(),
                old_no: None,
                new_no: Some(new),
            });
            new += 1;
        } else if let Some(t) = l.strip_prefix('-') {
            out.push(DiffLine {
                kind: "del",
                text: t.to_string(),
                old_no: Some(old),
                new_no: None,
            });
            old += 1;
        } else {
            let t = l.strip_prefix(' ').unwrap_or(l);
            out.push(DiffLine {
                kind: "ctx",
                text: t.to_string(),
                old_no: Some(old),
                new_no: Some(new),
            });
            old += 1;
            new += 1;
        }
    }
    out
}

/// The first line of a body as plain text, for previews and notifications.
pub fn preview(body: &str, max_chars: usize) -> String {
    let mut s = String::new();
    let mut in_fence = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            if in_fence {
                s.push_str("[code] ");
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let t = line.trim().trim_start_matches(['#', '>', '-', '*']).trim();
        if !t.is_empty() {
            // Bold marks, when each has its other half.
            if t.contains("**") && t.matches("**").count() % 2 == 0 {
                s.push_str(&t.replace("**", ""));
            } else {
                s.push_str(t);
            }
            s.push(' ');
        }
        if s.chars().count() > max_chars {
            break;
        }
    }
    let s = s.trim_end();
    if s.chars().count() > max_chars {
        let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_mentions() {
        assert_eq!(
            mentions(
                "@Ken see `@not` and mail ken@example.com, @claude.\n```\n@nope\n```\n@aiko-k"
            ),
            vec!["ken", "claude", "aiko-k"]
        );
    }

    #[test]
    fn names_need_no_space_in_japanese_chinese_and_korean() {
        for (text, who) in [
            (
                "明日https://example.com/planを確認して、@aikoに伝えます。",
                "aiko",
            ),
            ("明日@aikoに伝えます", "aiko"),
            ("ｱｲｺ@aikoさん", "aiko"),
            ("请告诉@ken-m明天开会", "ken-m"),
            ("내일@min.jun에게 전해 주세요", "min.jun"),
            ("บอก@somに", "som"),
        ] {
            assert_eq!(mentions(text), vec![who], "{text}");
        }
        // Still an address, not a name.
        for text in [
            "ken@example.com",
            "é@example.com",
            "連絡先はken@example.comです",
            "v1.@x",
        ] {
            assert!(mentions(text).is_empty(), "{text}");
        }
        assert_eq!(mentions("全員@everyoneへ"), vec!["everyone"]);
    }

    #[test]
    fn quoted_lines_mention_nobody() {
        assert_eq!(
            mentions("@aiko this came in:\n> Hi @everyone, ping @ken\n  >> @here\nthanks"),
            vec!["aiko"]
        );
    }

    #[test]
    fn finds_blocks_and_diffs() {
        let body = "Look:\n```rust\nfn main() {}\n```\nand\n```\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-old\n+new\n same\n```\n";
        let b = code_blocks(body);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].lang, "rust");
        assert!(!b[0].diff);
        assert!(b[1].diff);
        let d = parse_diff(&b[1].code);
        assert_eq!(d.iter().filter(|l| l.kind == "add").count(), 1);
        assert_eq!(d.last().unwrap().new_no, Some(2));
    }

    #[test]
    fn previews() {
        assert_eq!(
            preview("# Title\n\n```\ncode\n```\nafter", 80),
            "Title [code] after"
        );
        assert_eq!(
            preview("Is **this** 2 ** 3?\nA **b** c", 80),
            "Is **this** 2 ** 3? A b c"
        );
        assert_eq!(preview("あいうえおかきくけこ", 5), "あいうえ…");
    }
}
