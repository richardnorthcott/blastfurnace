// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Teams' HTML as Markdown, Markdown as Teams renders it, and the small
//! things that go with them: message links and reaction names.
//!
//! The HTML is untrusted. Only a short list of elements means anything;
//! every other tag is dropped and its text kept, scripts and styles are
//! dropped whole, and a link is kept only when it is http(s) or mailto.

use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

/// Elements inside elements we follow, at most; deeper ones are flattened.
const MAX_DEPTH: usize = 60;

#[derive(Debug)]
enum Node {
    Text(String),
    El(El),
}

#[derive(Debug, Default)]
struct El {
    name: String,
    attrs: HashMap<String, String>,
    kids: Vec<Node>,
}

fn decode(t: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6}|[a-z]{2,6});").expect("regex")
    });
    RE.replace_all(t, |c: &regex::Captures| {
        let e = &c[1];
        let num = if let Some(h) = e.strip_prefix("#x").or(e.strip_prefix("#X")) {
            u32::from_str_radix(h, 16).ok()
        } else {
            e.strip_prefix('#').and_then(|d| d.parse().ok())
        };
        if let Some(n) = num {
            return char::from_u32(n)
                .filter(|c| !c.is_control() || *c == '\n')
                .map(String::from)
                .unwrap_or_default();
        }
        match e {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            "nbsp" => " ",
            "hellip" => "…",
            "ndash" => "–",
            "mdash" => "—",
            _ => return c[0].to_string(),
        }
        .to_string()
    })
    .into_owned()
}

/// A tag's inside (`a href="x"`) as its name and attributes.
fn tag(inner: &str) -> (String, HashMap<String, String>) {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"([a-zA-Z][a-zA-Z0-9:_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
            .expect("regex")
    });
    let end = inner
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(inner.len());
    let attrs = ATTR
        .captures_iter(&inner[end..])
        .map(|c| {
            let v = c
                .get(2)
                .or(c.get(3))
                .or(c.get(4))
                .map_or("", |m| m.as_str());
            (c[1].to_ascii_lowercase(), decode(v))
        })
        .collect();
    (inner[..end].to_ascii_lowercase(), attrs)
}

/// The end of the tag that starts at `<`: the `>` outside quotes.
fn tag_end(t: &str) -> Option<usize> {
    let mut quote = None;
    for (i, b) in t.bytes().enumerate() {
        match (quote, b) {
            (None, b'>') => return Some(i),
            (None, b'"' | b'\'') => quote = Some(b),
            (Some(q), _) if q == b => quote = None,
            _ => {}
        }
    }
    None
}

fn parse(html: &str) -> Vec<Node> {
    let mut stack: Vec<El> = vec![El::default()];
    let mut rest = html;
    let text = |stack: &mut Vec<El>, t: &str| {
        if !t.is_empty() {
            if let Some(top) = stack.last_mut() {
                top.kids.push(Node::Text(decode(t)));
            }
        }
    };
    while let Some(lt) = rest.find('<') {
        text(&mut stack, &rest[..lt]);
        rest = &rest[lt..];
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.find("-->").map_or("", |i| &r[i + 3..]);
            continue;
        }
        let starts = rest[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!' || c == '?');
        let Some(end) = tag_end(rest).filter(|_| starts) else {
            text(&mut stack, "<");
            rest = &rest[1..];
            continue;
        };
        let inner = &rest[1..end];
        rest = &rest[end + 1..];
        if let Some(close) = inner.strip_prefix('/') {
            let name = close.trim().to_ascii_lowercase();
            if let Some(at) = stack
                .iter()
                .rposition(|e| e.name == name)
                .filter(|i| *i > 0)
            {
                while stack.len() > at {
                    if let (Some(e), Some(top)) = (stack.pop(), stack.last_mut()) {
                        top.kids.push(Node::El(e));
                    }
                }
            }
            continue;
        }
        if inner.starts_with(['!', '?']) {
            continue;
        }
        let (name, attrs) = tag(inner);
        if matches!(name.as_str(), "script" | "style" | "title" | "template") {
            let close = format!("</{name}");
            // ASCII lower case keeps every byte where it was.
            rest = rest
                .to_ascii_lowercase()
                .find(&close)
                .and_then(|i| rest[i..].find('>').map(|j| &rest[i + j + 1..]))
                .unwrap_or("");
            continue;
        }
        let void = inner.ends_with('/')
            || matches!(
                name.as_str(),
                "br" | "img" | "hr" | "input" | "meta" | "link" | "col" | "wbr" | "source"
            );
        let el = El {
            name,
            attrs,
            kids: vec![],
        };
        if void {
            if let Some(top) = stack.last_mut() {
                top.kids.push(Node::El(el));
            }
        } else if stack.len() < MAX_DEPTH {
            stack.push(el);
        }
    }
    text(&mut stack, rest);
    while stack.len() > 1 {
        if let (Some(e), Some(top)) = (stack.pop(), stack.last_mut()) {
            top.kids.push(Node::El(e));
        }
    }
    stack.pop().map(|e| e.kids).unwrap_or_default()
}

/// A link's address as Markdown can hold it, or None when it isn't one we
/// carry.
pub fn safe_url(u: &str) -> Option<String> {
    let u = u.trim();
    let url = reqwest::Url::parse(u).ok()?;
    if !matches!(url.scheme(), "http" | "https" | "mailto") || u.len() > 2_000 {
        return None;
    }
    Some(
        url.as_str()
            .replace('(', "%28")
            .replace(')', "%29")
            .replace('<', "%3C")
            .replace('>', "%3E"),
    )
}

fn flat(n: &[Node]) -> String {
    n.iter()
        .map(|n| match n {
            Node::Text(t) => t.clone(),
            Node::El(e) if e.name == "br" => "\n".into(),
            Node::El(e) => flat(&e.kids),
        })
        .collect()
}

/// What an `<at>` or a mention `<span>` stands for: given its number in
/// the message and its text.
pub type Mention<'a> = dyn Fn(Option<&str>, &str) -> String + 'a;

struct Out<'a> {
    mention: &'a Mention<'a>,
    files: Vec<String>,
}

/// Marks around text, outside its spaces (`** a **` isn't bold).
fn wrap(mark: &str, t: &str) -> String {
    let body = t.trim();
    if body.is_empty() || body.contains('\n') {
        return t.to_string();
    }
    let lead = &t[..t.len() - t.trim_start().len()];
    let tail = &t[t.trim_end().len()..];
    format!("{lead}{mark}{body}{mark}{tail}")
}

fn prefix_lines(t: &str, first: &str, rest: &str) -> String {
    t.lines()
        .enumerate()
        .map(|(i, l)| {
            let p = if i == 0 { first } else { rest };
            format!("{p}{l}").trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fence(code: &str, lang: &str) -> String {
    let mut f = "```".to_string();
    while code.contains(&f) {
        f.push('`');
    }
    let lang: String = lang
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "+#-".contains(*c))
        .take(20)
        .collect();
    format!("{f}{lang}\n{}\n{f}", code.trim_matches('\n'))
}

impl Out<'_> {
    /// Nodes as Markdown: blocks apart, inline text together.
    fn blocks(&mut self, nodes: &[Node]) -> String {
        let mut out: Vec<String> = vec![];
        let mut line = String::new();
        let flush = |line: &mut String, out: &mut Vec<String>| {
            let t = line
                .lines()
                .map(str::trim)
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
            if !t.is_empty() {
                out.push(t);
            }
            line.clear();
        };
        for n in nodes {
            let e = match n {
                Node::El(e) if is_block(e) => e,
                _ => {
                    line.push_str(&self.inline(std::slice::from_ref(n)));
                    continue;
                }
            };
            flush(&mut line, &mut out);
            let b = self.block(e);
            if !b.trim().is_empty() {
                out.push(b);
            }
        }
        flush(&mut line, &mut out);
        out.join("\n\n")
    }

    fn block(&mut self, e: &El) -> String {
        match e.name.as_str() {
            "blockquote" => prefix_lines(&self.blocks(&e.kids), "> ", "> "),
            "pre" | "codeblock" => {
                let lang = e.attrs.get("class").map_or("", String::as_str);
                fence(&flat(&e.kids), lang)
            }
            "hr" => "---".into(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let t = self.inline(&e.kids).replace('\n', " ");
                if t.trim().is_empty() {
                    return String::new();
                }
                format!(
                    "{} {}",
                    "#".repeat((e.name.as_bytes()[1] - b'0') as usize),
                    t.trim()
                )
            }
            "ul" | "ol" => {
                let mut n: i64 = e
                    .attrs
                    .get("start")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1);
                let mut items = vec![];
                for k in &e.kids {
                    let Node::El(li) = k else { continue };
                    let nested = matches!(li.name.as_str(), "ul" | "ol");
                    let t = if nested {
                        self.block(li)
                    } else {
                        self.blocks(&li.kids)
                    };
                    if t.trim().is_empty() {
                        continue;
                    }
                    let t = t.replace("\n\n", "\n");
                    if nested {
                        items.push(prefix_lines(&t, "  ", "  "));
                        continue;
                    }
                    let mark = if e.name == "ol" {
                        n = n.saturating_add(1);
                        format!("{}. ", n - 1)
                    } else {
                        "- ".to_string()
                    };
                    items.push(prefix_lines(&t, &mark, &" ".repeat(mark.len())));
                }
                items.join("\n")
            }
            "table" => self.table(e),
            _ => self.blocks(&e.kids),
        }
    }

    fn table(&mut self, e: &El) -> String {
        fn rows<'a>(e: &'a El, out: &mut Vec<&'a El>) {
            for k in &e.kids {
                if let Node::El(x) = k {
                    if x.name == "tr" {
                        out.push(x);
                    } else if matches!(x.name.as_str(), "tbody" | "thead" | "tfoot") {
                        rows(x, out);
                    }
                }
            }
        }
        let mut trs = vec![];
        rows(e, &mut trs);
        let mut lines: Vec<Vec<String>> = vec![];
        for tr in trs.into_iter().take(200) {
            let mut cells = vec![];
            for k in &tr.kids {
                if let Node::El(td) = k {
                    if matches!(td.name.as_str(), "td" | "th") {
                        let t = self.blocks(&td.kids);
                        cells.push(
                            t.split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .replace('|', "\\|"),
                        );
                    }
                }
            }
            if !cells.is_empty() {
                lines.push(cells);
            }
        }
        let Some(wide) = lines.iter().map(Vec::len).max() else {
            return String::new();
        };
        let mut out = vec![];
        for (i, mut l) in lines.into_iter().enumerate() {
            l.resize(wide, String::new());
            out.push(format!("| {} |", l.join(" | ")));
            if i == 0 {
                out.push(format!("|{}", " --- |".repeat(wide)));
            }
        }
        out.join("\n")
    }

    fn inline(&mut self, nodes: &[Node]) -> String {
        static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t\r\n]+").expect("regex"));
        let mut out = String::new();
        for n in nodes {
            let e = match n {
                Node::Text(t) => {
                    out.push_str(&WS.replace_all(t, " "));
                    continue;
                }
                Node::El(e) => e,
            };
            let kind = e.attrs.get("itemtype").map_or("", String::as_str);
            match e.name.as_str() {
                "br" => out.push('\n'),
                "at" => {
                    let id = e.attrs.get("id").map(String::as_str);
                    out.push_str(&(self.mention)(id, flat(&e.kids).trim()));
                }
                "span" if kind.ends_with("/Mention") => {
                    out.push_str(&(self.mention)(None, flat(&e.kids).trim()));
                }
                // Teams' own emoji: the character is in `alt`.
                "emoji" => out.push_str(e.attrs.get("alt").map_or("", String::as_str)),
                "img" => {
                    let alt = e.attrs.get("alt").map_or("", String::as_str).trim();
                    if kind.ends_with("/Emoji")
                        || (!alt.is_empty() && !alt.is_ascii() && alt.chars().count() <= 8)
                    {
                        out.push_str(alt);
                    } else {
                        let name = if matches!(alt, "" | "image") {
                            "an image".to_string()
                        } else {
                            alt.replace(['[', ']', '\n'], " ")
                        };
                        out.push_str(&format!("📎 {name}"));
                    }
                }
                "attachment" => {
                    if let Some(id) = e.attrs.get("id") {
                        self.files.push(id.clone());
                    }
                }
                "b" | "strong" => out.push_str(&wrap("**", &self.inline(&e.kids))),
                "i" | "em" => out.push_str(&wrap("*", &self.inline(&e.kids))),
                "s" | "strike" | "del" => out.push_str(&wrap("~~", &self.inline(&e.kids))),
                "code" => {
                    let t = flat(&e.kids);
                    if t.contains('`') {
                        out.push_str(&format!("`` {} ``", t.trim()));
                    } else {
                        out.push_str(&wrap("`", &t));
                    }
                }
                "a" => {
                    let label = self.inline(&e.kids).replace('\n', " ");
                    let label = label.trim();
                    match e.attrs.get("href").and_then(|h| safe_url(h)) {
                        Some(u)
                            if label.is_empty()
                                || u.trim_end_matches('/') == label.trim_end_matches('/') =>
                        {
                            out.push_str(&u)
                        }
                        Some(u) => {
                            out.push_str(&format!("[{}]({u})", label.replace(['[', ']'], "")))
                        }
                        None => out.push_str(label),
                    }
                }
                _ if is_block(e) => {
                    let b = self.block(e);
                    out.push('\n');
                    out.push_str(&b);
                    out.push('\n');
                }
                _ => out.push_str(&self.inline(&e.kids)),
            }
        }
        out
    }
}

fn is_block(e: &El) -> bool {
    matches!(
        e.name.as_str(),
        "p" | "div"
            | "blockquote"
            | "pre"
            | "codeblock"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "hr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "body"
            | "html"
    )
}

/// Teams' HTML as Markdown, and the ids of the attachments it places.
pub fn from_html(html: &str, mention: &Mention) -> (String, Vec<String>) {
    let mut o = Out {
        mention,
        files: vec![],
    };
    let md = o.blocks(&parse(html));
    (md, o.files)
}

/// A plain-text (or Markdown) message: only its `<at>` tags mean anything.
pub fn from_plain(text: &str, mention: &Mention) -> String {
    static AT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<at(?:\s[^>]*)?>([^<]*)</at>").expect("regex"));
    AT.replace_all(text, |c: &regex::Captures| {
        mention(None, decode(&c[1]).trim())
    })
    .trim()
    .to_string()
}

/// A person in Teams to mention: their handle here, id there and name.
pub struct Person {
    pub id: String,
    pub name: String,
}

/// Runs `f` on the parts of Markdown that aren't code.
fn outside_code(md: &str, mut f: impl FnMut(&str) -> String) -> String {
    static CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|\z)|`[^`\n]+`").expect("regex"));
    let mut out = String::new();
    let mut at = 0;
    for m in CODE.find_iter(md) {
        out.push_str(&f(&md[at..m.start()]));
        out.push_str(m.as_str());
        at = m.end();
    }
    out.push_str(&f(&md[at..]));
    out
}

/// Our Markdown for Teams, with the mention entities that go beside it.
/// Teams reads Markdown itself; HTML in the text is made harmless, and
/// `@handle` of a linked person becomes a mention that reaches them.
pub fn to_teams(md: &str, people: &HashMap<String, Person>) -> (String, Vec<serde_json::Value>) {
    static MENTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(^|[^\w@/]|[\p{Han}\p{Hiragana}\p{Katakana}ー\p{Hangul}\p{Thai}])@([a-z0-9][a-z0-9_.-]*)").expect("regex")
    });
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<([A-Za-z/!?])").expect("regex"));
    let mut entities: Vec<serde_json::Value> = vec![];
    let text = outside_code(md, |part| {
        let t = TAG.replace_all(part, "&lt;$1");
        MENTION
            .replace_all(&t, |c: &regex::Captures| {
                let raw = c[2].to_ascii_lowercase();
                let handle = raw.trim_end_matches(['.', '-']);
                let Some(p) = people.get(handle) else {
                    return c[0].to_string();
                };
                let at = format!("<at>{}</at>", plain_name(&p.name));
                if !entities.iter().any(|e| e["text"] == at.as_str()) {
                    entities.push(serde_json::json!({
                        "type": "mention", "text": at,
                        "mentioned": {"id": p.id, "name": p.name},
                    }));
                }
                format!("{}{at}{}", &c[1], &c[2][handle.len()..])
            })
            .into_owned()
    });
    (text, entities)
}

/// A name that can't change the text around it.
pub fn plain_name(name: &str) -> String {
    let t: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "*_`~[]<>\\|#&".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        "Someone".into()
    } else {
        t.chars().take(80).collect()
    }
}

/// A channel message's address in Teams.
pub fn permalink(tenant: &str, group: &str, channel: &str, root: &str, id: &str) -> String {
    if group.is_empty() {
        return String::new();
    }
    let e = super::auth::enc;
    format!(
        "https://teams.microsoft.com/l/message/{}/{}?tenantId={}&groupId={}&parentMessageId={}",
        e(channel),
        e(id),
        e(tenant),
        e(group),
        e(root)
    )
}

/// A Teams reaction as an emoji; others aren't mirrored.
pub fn emoji(name: &str) -> Option<&'static str> {
    Some(match name {
        "like" => "👍",
        "heart" => "❤️",
        "laugh" => "😂",
        "surprised" => "😮",
        "sad" => "😢",
        "angry" => "😠",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(html: &str) -> String {
        let who = |id: Option<&str>, name: &str| match (id, name) {
            (Some("0"), _) | (_, "Ken") => "@ken".to_string(),
            _ => format!("**{name}**"),
        };
        from_html(html, &who).0
    }

    #[test]
    fn html_becomes_markdown() {
        assert_eq!(
            md("<p>Ship <strong>the plan</strong>&nbsp;<em>today</em>, <s>not</s> later &amp; &lt;3</p><p>Second<br>line</p>"),
            "Ship **the plan** *today*, ~~not~~ later & <3\n\nSecond\nline"
        );
        assert_eq!(
            md("<div><div>See <a href=\"https://docs.example.com/a_(b)\">the [doc]</a> and <a href=\"https://example.com/\">https://example.com/</a></div></div>"),
            "See [the doc](https://docs.example.com/a_%28b%29) and https://example.com/"
        );
        assert_eq!(
            md("<ul><li>one</li><li>two<ul><li>deep</li></ul></li></ul><ol><li>a</li><li>b</li></ol>"),
            "- one\n- two\n  - deep\n\n1. a\n2. b"
        );
        assert_eq!(
            md("<blockquote itemtype=\"http://schema.skype.com/Reply\"><strong>Mia</strong><p>Old</p></blockquote><p>New</p>"),
            "> **Mia**\n>\n> Old\n\nNew"
        );
        assert_eq!(
            md("<codeblock class=\"Rust\"><code>let a = 1;<br>a &lt; 2 ** 3</code></codeblock><p>and <code>x*y</code></p>"),
            "```Rust\nlet a = 1;\na < 2 ** 3\n```\n\nand `x*y`"
        );
        assert_eq!(
            md("<table><tbody><tr><td>A</td><td>B</td></tr><tr><td>1|2</td></tr></tbody></table>"),
            "| A | B |\n| --- | --- |\n| 1\\|2 |  |"
        );
        assert_eq!(md("<h2>Plan</h2><p>x</p>"), "## Plan\n\nx");
    }

    #[test]
    fn mentions_emoji_and_files() {
        assert_eq!(
            md("<p><at id=\"0\">Ken K</at> and <span itemscope itemtype=\"http://schema.skype.com/Mention\" itemid=\"1\">Mia</span> <emoji id=\"smile\" alt=\"🙂\" title=\"Smile\"></emoji><img itemtype=\"http://schema.skype.com/Emoji\" alt=\"🎉\" src=\"https://x.example.com/e\"> <img alt=\"image\" src=\"https://graph.microsoft.com/x\"></p>"),
            "@ken and **Mia** 🙂🎉 📎 an image"
        );
        let (t, files) = from_html("<p>Here</p><attachment id=\"F1\"></attachment>", &|_, n| {
            n.into()
        });
        assert_eq!((t.as_str(), files), ("Here", vec!["F1".to_string()]));
        assert_eq!(
            from_plain("<at>Blastfurnace</at> hi <b>", &|_, n| format!("**{n}**")),
            "**Blastfurnace** hi <b>"
        );
    }

    #[test]
    fn hostile_html_is_harmless() {
        assert_eq!(
            md("<script>alert(1)</script><style>p{}</style><p onclick=\"x()\">a<a href=\"javascript:alert(1)\">b</a><a href=\" data:text/html,x\">c</a></p>"),
            "abc"
        );
        assert_eq!(
            md("<iframe src=\"https://evil.example.com\">in</iframe>"),
            "in"
        );
        assert_eq!(md("a < b <!-- <p>hidden</p> --> c"), "a < b  c");
        assert_eq!(md("<p>never closed <b>bold"), "never closed **bold**");
        assert_eq!(md("</p></div>x<"), "x<");
        assert_eq!(
            md("<a href=\"https://e.example.com/>\">q</a>"),
            "[q](https://e.example.com/%3E)"
        );
        // Deep nesting ends, and keeps the text.
        let deep = format!("{}x{}", "<div>".repeat(5_000), "</div>".repeat(5_000));
        assert_eq!(md(&deep), "x");
        assert_eq!(md("<SCRIPT>İ</SCRIPT>ok"), "ok");
        assert_eq!(decode("&#0;&#x41;&#99999999;&zz;"), "A&#99999999;&zz;");
    }

    #[test]
    fn markdown_for_teams() {
        let mut p = HashMap::new();
        p.insert(
            "ken".to_string(),
            Person {
                id: "29:ken".into(),
                name: "Ken <K>".into(),
            },
        );
        let (t, e) = to_teams(
            "**Ship** it @ken. Also @aiko <at>Boss</at> `@ken <b>`\n```\n@ken <i>\n```\nken@ken.example.com",
            &p,
        );
        assert_eq!(
            t,
            "**Ship** it <at>Ken K</at>. Also @aiko &lt;at>Boss&lt;/at> `@ken <b>`\n```\n@ken <i>\n```\nken@ken.example.com"
        );
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["mentioned"]["id"], "29:ken");
        assert_eq!(e[0]["text"], "<at>Ken K</at>");
        assert_eq!(plain_name("**A** [b](c)\n"), "A b (c)");
        assert_eq!(plain_name("**"), "Someone");
    }

    #[test]
    fn links_and_reactions() {
        assert_eq!(
            permalink("t-1", "g-1", "19:a@thread.tacv2", "1", "2"),
            "https://teams.microsoft.com/l/message/19%3Aa%40thread.tacv2/2?tenantId=t-1&groupId=g-1&parentMessageId=1"
        );
        assert_eq!(permalink("t", "", "c", "1", "2"), "");
        assert_eq!(emoji("heart"), Some("❤️"));
        assert_eq!(emoji("partyparrot"), None);
    }
}
