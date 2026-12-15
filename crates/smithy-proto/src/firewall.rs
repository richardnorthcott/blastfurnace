// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The prompt firewall: keeps keys, secrets and passwords from leaving in
//! posts, code, agent prompts and output, the Library, memory and calls to
//! AI providers. Every client checks before it signs; the server checks
//! again before it accepts or sends anything on.
//!
//! The rules are deterministic (no model sees the text) and modelled on
//! FrontierStack's SecretGuard: known key shapes, `name = value`
//! assignments, Bearer tokens, passwords in URLs and private key blocks.
//! Placeholders ("changeme", "${TOKEN}", "xxxx") are left alone.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Nothing is checked (not recommended).
    Off,
    /// The sender is told and must confirm; the server lets it through.
    Warn,
    /// The secret is replaced with a marker and the rest goes.
    Redact,
    /// Nothing with a secret in it goes.
    #[default]
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    #[serde(default)]
    pub mode: Mode,
    /// Direct messages between people (no agents in them) aren't checked.
    #[serde(default = "yes")]
    pub exempt_dms: bool,
}

fn yes() -> bool {
    true
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            mode: Mode::Block,
            exempt_dms: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub kind: &'static str,
    /// Byte range of the secret itself.
    pub start: usize,
    pub end: usize,
}

struct Rule {
    kind: &'static str,
    re: Regex,
    /// Which capture group holds the secret (0: the whole match).
    group: usize,
    check_placeholder: bool,
}

fn rules() -> &'static [Rule] {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |kind, pat: &str, group, check_placeholder| Rule { kind, re: Regex::new(pat).expect("firewall rule"), group, check_placeholder };
        vec![
            r("private key", r"(?s)-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----|\z)", 0, false),
            r("Anthropic key", r"\bsk-ant-[A-Za-z0-9_-]{20,}", 0, false),
            r("OpenAI key", r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{32,}", 0, false),
            r("GitHub token", r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{40,})", 0, false),
            r("GitLab token", r"\bglpat-[A-Za-z0-9_-]{20,}", 0, false),
            r("AWS key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", 0, false),
            r("AWS secret", r#"(?i)aws.{0,20}?(?:secret|private).{0,20}?[=:]\s*["']?([A-Za-z0-9/+=]{40})\b"#, 1, false),
            r("Google key", r"\bAIza[0-9A-Za-z_-]{35}\b", 0, false),
            r("Slack token", r"\bxox[abposr]-[A-Za-z0-9-]{10,}", 0, false),
            r("Slack webhook", r"https://hooks\.slack\.com/services/[A-Za-z0-9/_-]{20,}", 0, false),
            r("Stripe key", r"\b(?:sk|rk)_live_[A-Za-z0-9]{20,}", 0, false),
            r("SendGrid key", r"\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{20,}", 0, false),
            r("npm token", r"\bnpm_[A-Za-z0-9]{36}\b", 0, false),
            r("PyPI token", r"\bpypi-[A-Za-z0-9_-]{50,}", 0, false),
            r("Hugging Face token", r"\bhf_[A-Za-z0-9]{34,}\b", 0, false),
            r("Azure key", r"(?i)\b(?:AccountKey|SharedAccessKey)=([A-Za-z0-9+/=]{40,})", 1, false),
            r("JSON Web Token", r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}", 0, false),
            r("password in a URL", r"(?i)\b[a-z][a-z0-9+.-]*://[^/\s:@]+:([^/\s@]{6,})@", 1, true),
            r("Bearer token", r"(?i)\bbearer\s+([A-Za-z0-9._~+/=-]{16,})", 1, true),
            r(
                "password or key",
                r#"(?i)(?:^|[^a-z])(?:password|passwd|pwd|passphrase|secret|token|api[_-]?key|apikey|access[_-]?key|secret[_-]?key|client[_-]?secret|auth[_-]?token|private[_-]?key)["']?\s*(?:=|:|=>)\s*["']?([^\s"'&,;<>`]{8,200})"#,
                1,
                true,
            ),
        ]
    })
}

/// Values that look like placeholders or are already redacted.
pub fn is_placeholder(v: &str) -> bool {
    let l = v.to_lowercase();
    if l.chars().count() < 8 {
        return true;
    }
    let distinct: std::collections::HashSet<char> = l.chars().collect();
    if distinct.len() <= 2 {
        return true;
    }
    const MARKERS: [&str; 22] = [
        "***",
        "‹",
        "›",
        "<",
        ">",
        "${",
        "$(",
        "redacted",
        "example",
        "changeme",
        "placeholder",
        "your_",
        "your-",
        "xxxx",
        "dummy",
        "secret_here",
        "password_here",
        "%s",
        "{{",
        "process.env",
        "os.environ",
        "getenv",
    ];
    MARKERS.iter().any(|m| l.contains(m))
        || l.starts_with('$')
        || l.starts_with("env.")
        || l.starts_with("std::env")
}

/// Every secret in the text, in order, without overlaps.
pub fn scan(text: &str) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for rule in rules() {
        for c in rule.re.captures_iter(text) {
            let Some(m) = c.get(rule.group) else { continue };
            if rule.check_placeholder && is_placeholder(m.as_str()) {
                continue;
            }
            out.push(Finding {
                kind: rule.kind,
                start: m.start(),
                end: m.end(),
            });
        }
    }
    out.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end)));
    let mut kept: Vec<Finding> = Vec::new();
    for f in out {
        if kept.last().is_some_and(|k| f.start < k.end) {
            continue;
        }
        kept.push(f);
    }
    kept
}

/// The text with every secret replaced by a marker naming what it was.
pub fn redact(text: &str) -> (String, Vec<Finding>) {
    let found = scan(text);
    if found.is_empty() {
        return (text.to_string(), found);
    }
    let mut s = String::with_capacity(text.len());
    let mut at = 0;
    for f in &found {
        s.push_str(&text[at..f.start]);
        s.push_str(&format!("‹redacted {}›", f.kind));
        at = f.end;
    }
    s.push_str(&text[at..]);
    (s, found)
}

/// What was found, in words, for an error message.
pub fn describe(found: &[Finding]) -> String {
    let mut kinds: Vec<&str> = found.iter().map(|f| f.kind).collect();
    kinds.dedup();
    let n = found.len();
    format!(
        "{} ({})",
        if n == 1 {
            "a secret".to_string()
        } else {
            format!("{n} secrets")
        },
        kinds.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_and_spares() {
        let bad = [
            "export ANTHROPIC_API_KEY=sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345",
            "token: ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
            "AKIAIOSFODNN7EXAMPLQ is the id",
            "curl -H 'Authorization: Bearer abcdef0123456789abcdef'",
            "postgres://app:hunter2hunter2@db.internal/app",
            "DB_PASSWORD=\"Tr0ub4dor&3xyz\"",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----",
            "let key = \"AIzaSyA1234567890abcdefghijklmnopqrstuv\";",
        ];
        for b in bad {
            assert!(!scan(b).is_empty(), "missed: {b}");
        }
        let fine = [
            "password=changeme",
            "api_key = ${API_KEY}",
            "let token = std::env::var(\"TOKEN\")?;",
            "token: process.env.GITHUB_TOKEN",
            "The password policy needs 12 characters.",
            "DB_PASSWORD=********",
            "secret: ‹redacted password or key›",
            "fn parse_diff(code: &str) -> Vec<DiffLine>",
        ];
        for f in fine {
            assert!(scan(f).is_empty(), "false alarm: {f} {:?}", scan(f));
        }
        let (r, f) =
            redact("key sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345 and pwd=Sup3rS3cretPass!");
        assert_eq!(f.len(), 2);
        assert_eq!(
            r,
            "key ‹redacted Anthropic key› and pwd=‹redacted password or key›"
        );
        assert!(scan(&r).is_empty(), "redacted text is clean");
    }
}
