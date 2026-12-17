// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Links in card fields (spec §5.13): which schemes a card may carry, and
//! how an app should open them.
//!
//! A card field's `value` is a link when it is one URI: a scheme
//! (RFC 3986: a letter, then letters, digits, `+`, `-` or `.`), a colon,
//! and more, with no whitespace. Schemes that run code or read the
//! device (`javascript:`, `vbscript:`, `data:`, `file:`, `blob:`,
//! `filesystem:`) are refused in new cards by every replica. `http` and
//! `https` open as web links. Other schemes are app links: an app opens
//! one the server lists in `link_schemes` (the admin's allowlist,
//! `butter`, `blastfurnace` and `mailto` unless changed) and asks the
//! person before opening any other.

use anyhow::{ensure, Result};

/// Schemes no card may carry, whatever the server allows.
pub const BLOCKED_LINK_SCHEMES: &[&str] = &[
    "javascript",
    "vbscript",
    "data",
    "file",
    "blob",
    "filesystem",
];

/// The app schemes a server allows unless its admin changes the list.
pub const DEFAULT_LINK_SCHEMES: &[&str] = &["blastfurnace", "butter", "mailto"];

/// How an app treats a card field's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKind {
    /// Not a link: show it as text.
    Text,
    /// An http(s) link.
    Web,
    /// An app link whose scheme the server allows: open it.
    App(String),
    /// An app link of another scheme: ask the person before opening it.
    Ask(String),
    /// A scheme no card may carry.
    Blocked(String),
}

/// The scheme of `value`, lower-cased, when the value is one URI.
pub fn link_scheme(value: &str) -> Option<String> {
    // Leading and trailing spaces and control characters are what a browser
    // would drop before reading the scheme ("\tjavascript:"), so they don't
    // hide one.
    let v = value.trim_matches(|c: char| c.is_whitespace() || c.is_control());
    if v.is_empty() || v.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, rest) = v.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic()
        || scheme.len() > 32
        || rest.is_empty()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

/// A well-formed scheme name for an allowlist: lower case, 1 to 32 of
/// letters, digits, `+`, `-`, `.`, starting with a letter; not http(s) and
/// not a blocked one.
pub fn check_app_scheme(scheme: &str) -> Result<()> {
    ensure!(
        link_scheme(&format!("{scheme}:x")).as_deref() == Some(scheme),
        "`{scheme}` isn't a scheme name (lower-case letters, digits, +, -, .)"
    );
    ensure!(
        !BLOCKED_LINK_SCHEMES.contains(&scheme),
        "`{scheme}:` links are never allowed"
    );
    ensure!(
        !matches!(scheme, "http" | "https"),
        "http and https are always allowed"
    );
    Ok(())
}

/// What `value` is, given the server's allowed app schemes.
pub fn classify(value: &str, allowed: &[String]) -> LinkKind {
    match link_scheme(value) {
        None => LinkKind::Text,
        Some(s) if s == "http" || s == "https" => LinkKind::Web,
        Some(s) if BLOCKED_LINK_SCHEMES.contains(&s.as_str()) => LinkKind::Blocked(s),
        Some(s) if allowed.iter().any(|a| a.eq_ignore_ascii_case(&s)) => LinkKind::App(s),
        Some(s) => LinkKind::Ask(s),
    }
}

/// Refuses a value that is a link of a blocked scheme.
pub fn check_value(value: &str) -> Result<()> {
    if let Some(s) = link_scheme(value) {
        ensure!(
            !BLOCKED_LINK_SCHEMES.contains(&s.as_str()),
            "card: `{s}:` links aren't allowed"
        );
    }
    Ok(())
}

/// For links an integration sends (a space hook's `links`, say): http(s)
/// or an allowed app scheme, nothing else.
pub fn check_strict(url: &str, allowed: &[String]) -> Result<()> {
    ensure!(url.len() <= 500, "a link is at most 500 bytes");
    match classify(url, allowed) {
        LinkKind::Web | LinkKind::App(_) => Ok(()),
        LinkKind::Text => anyhow::bail!("`{url}` isn't a link"),
        LinkKind::Ask(s) => anyhow::bail!(
            "`{s}:` links aren't allowed on this server (it allows http, https{})",
            allowed.iter().map(|a| format!(", {a}")).collect::<String>()
        ),
        LinkKind::Blocked(s) => anyhow::bail!("`{s}:` links are never allowed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes() {
        let allowed: Vec<String> = DEFAULT_LINK_SCHEMES.iter().map(|s| s.to_string()).collect();
        assert_eq!(classify("https://example.com/x", &allowed), LinkKind::Web);
        assert_eq!(
            classify("butter://message/1?mid=a", &allowed),
            LinkKind::App("butter".into())
        );
        assert_eq!(
            classify("mailto:kim@example.com", &allowed),
            LinkKind::App("mailto".into())
        );
        assert_eq!(
            classify("zoommtg://join?x=1", &allowed),
            LinkKind::Ask("zoommtg".into())
        );
        for bad in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            " \tjavascript:alert(1)",
            "data:text/html;base64,PHA+",
            "file:///etc/passwd",
            "vbscript:msgbox",
            "blob:https://x/1",
        ] {
            assert!(
                matches!(classify(bad, &allowed), LinkKind::Blocked(_)),
                "{bad}"
            );
            assert!(check_value(bad).is_err(), "{bad}");
        }
        for text in ["Open", "10:30", "Due: Friday", "a b:c", "1x:y", "x:"] {
            assert_eq!(classify(text, &allowed), LinkKind::Text, "{text}");
            assert!(check_value(text).is_ok());
        }
        assert!(check_strict("butter://m/1", &allowed).is_ok());
        assert!(check_strict("zoommtg://j", &allowed).is_err());
        assert!(check_strict("plain words", &allowed).is_err());
        assert!(check_app_scheme("zoommtg").is_ok());
        assert!(check_app_scheme("javascript").is_err());
        assert!(check_app_scheme("https").is_err());
        assert!(check_app_scheme("Bad Scheme").is_err());
    }
}
