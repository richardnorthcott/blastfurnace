// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The documentation sections made from the code, so they can't drift.
//!
//! A generated section sits between `<!-- generated:NAME begin -->` and
//! `<!-- generated:NAME end -->` and is never edited by hand. The test
//! here fails when one is stale; regenerate them all with
//!
//! ```text
//! BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs
//! ```
//!
//! What is generated, and from what:
//!
//! - spec §7.4: which features are above version 1 (`feature-versions`),
//!   and the features specified only in PROTOCOL.md
//!   (`features-informative`): the server's `FEATURES` less the names in
//!   the §7.4 table, which stays hand-written.
//! - spec §5.13: the card actions table (`card-actions`), one row per
//!   entry of `blastfurnace_proto::CARD_ACTIONS`, from [`CARD_ACTION_DOCS`]
//!   below; each row's "Asks first" is checked against the client's
//!   confirm rule (`cards::needs_confirming`).
//! - The protocol reference's index (`docs/protocol/README.md`,
//!   `protocol-index`) and the old `docs/PROTOCOL.md`'s list of where each
//!   section went (`protocol-moved`): every file in `docs/protocol/`, its
//!   title (`#`) and its sections (`##`) with their anchors.
//! - The HTTP API reference (`docs/reference/http-api.md`, `http-routes`):
//!   every `.route("…", …)` in the server's source (Axum keeps its route
//!   table private), linked to the spec and `docs/protocol/` sections
//!   that name its path (with its method, where one does), or else with
//!   its handler's first doc sentence.
//! - The actions reference (`docs/reference/actions.md`, `actions`): every
//!   entry of `ACTIONS`, with its capabilities (`capability.rs`)
//!   (`actions.rs`).
//! - The MCP reference (`docs/reference/mcp.md`, `mcp-tools` and
//!   `mcp-person-only`): the tools `mcp::tools` offers, with their hints,
//!   whether a one-workspace session offers them, and whether the server's
//!   `/mcp` does.
//!
//! Checked but not generated: `FEATURES` and `CLIENT_FEATURES` are
//! identical and sorted; every name in the §7.4 table is a feature; every
//! `blastfurnace-…-vN` label in the code is in spec §3.5, and the reverse
//! (the table's descriptions are prose, so it stays hand-written).

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const REGENERATE: &str =
    "BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs";
const SPEC: &str = "docs/spec/blastfurnace-protocol-1.0.md";
const PROTOCOL_INDEX: &str = "docs/protocol/README.md";
const PROTOCOL_MOVED: &str = "docs/PROTOCOL.md";
const HTTP_API: &str = "docs/reference/http-api.md";
const ACTIONS_REF: &str = "docs/reference/actions.md";
const MCP_REF: &str = "docs/reference/mcp.md";

/// One row of spec §5.13's card actions table.
struct CardActionDoc {
    action: &'static str,
    /// What a press does (Markdown).
    does: &'static str,
    /// Which presses need the person's yes first (Markdown).
    asks: &'static str,
}

/// The card actions table of spec §5.13. A new entry in `CARD_ACTIONS` needs
/// a row here (and presses for it in [`confirm_cases`]).
const CARD_ACTION_DOCS: &[CardActionDoc] = &[
    CardActionDoc {
        action: "ai_borrow_answer",
        does: "approve or decline the request to run an agent on the caller's lent AI that the card is for; servers MUST refuse it unless the card's post is that request's card and the caller is its lender (*feature `ai.lend`*)",
        asks: "every press whose `approve` isn't `false`",
    },
    CardActionDoc {
        action: "app_action",
        does: "send the press back to the app that wrote the card, as a new interaction carrying the button's `custom_id` (*feature `apps`*, [§9.5](#95-app-webhooks-and-interaction-tokens))",
        asks: "every press whose params carry `\"confirm\": true`",
    },
    CardActionDoc {
        action: "automod_review",
        does: "approve or reject a post or comment auto-mod holds (moderators; *feature `automod`*)",
        asks: "no",
    },
    CardActionDoc {
        action: "basecamp_action",
        does: "comment on, complete or reopen the Basecamp item the post came from",
        asks: "every press whose `do` isn't `comment`",
    },
    CardActionDoc {
        action: "event_rsvp",
        does: "answer the community event the post announces: going, interested or none (*feature `events.rsvp`*)",
        asks: "no",
    },
    CardActionDoc {
        action: "forge_action",
        does: "comment on, label, close or reopen the pull request or issue the post is linked to; merge or review the pull request; merge the stack it is in, put it in or take it out of the merge queue, or approve, close or queue every open change of the swarm the post is",
        asks: "every press whose `do` isn't `comment` (close, reopen, label, merge, review, …)",
    },
    CardActionDoc {
        action: "form_submissions",
        does: "list a form's responses (space admins)",
        asks: "no",
    },
    CardActionDoc {
        action: "mcp_answer",
        does: "let an agent's run make the one change the card shows through a remote MCP server, or not; servers MUST take it only from the person whose sign-in the MCP server uses, once (*feature `mcp.changes`*)",
        asks: "every press whose `approve` isn't `false`",
    },
    CardActionDoc {
        action: "meeting_tasks",
        does: "make the meeting's action items to-dos on the post",
        asks: "no",
    },
    CardActionDoc {
        action: "poll_vote",
        does: "vote in the poll on the post (*feature `polls`*)",
        asks: "no",
    },
    CardActionDoc {
        action: "react",
        does: "react to the post or comment",
        asks: "no",
    },
    CardActionDoc {
        action: "resolve",
        does: "resolve the post",
        asks: "no",
    },
    CardActionDoc {
        action: "run_permission",
        does: "answer the permission request an ACP agent's run on the post waits on (*feature `acp`*)",
        asks: "every press whose `kind` param doesn't start with `reject`",
    },
    CardActionDoc {
        action: "skill_review",
        does: "approve or send back the skill version whose review post the card is on (*feature `skills`*)",
        asks: "every press whose `decision` isn't `reject`",
    },
    CardActionDoc {
        action: "t3_action",
        does: "reply in, answer a question in, or stop the turn of the T3 Code thread the post came from (*feature `t3code`*)",
        asks: "every press whose `do` isn't `reply`",
    },
    CardActionDoc {
        action: "tool_action",
        does: "act on the tool item (Linear, Jira, …) the post came from",
        asks: "every press whose `do` isn't `comment`",
    },
    CardActionDoc {
        action: "voice_join",
        does: "join the huddle the card is for; a client MUST check that the room's `card_post` or `post` is the card's post (*feature `voice`*)",
        asks: "no; the app starts sending audio only once the person is in the call",
    },
    CardActionDoc {
        action: "workflow_answer",
        does: "let the workflow step the card is for go on, or not; servers MUST take it only from a person who runs the workflow's space, once (*feature `workflows.standing`*)",
        asks: "every press whose `approve` isn't `false`",
    },
];

/// Presses of each card action, and whether each needs the person's yes.
fn confirm_cases(action: &str) -> Vec<(Value, bool)> {
    match action {
        "ai_borrow_answer" | "mcp_answer" | "workflow_answer" => vec![
            (json!({"approve": true}), true),
            (json!({"approve": false}), false),
        ],
        "app_action" => vec![(json!({}), false), (json!({"confirm": true}), true)],
        "basecamp_action" | "forge_action" | "tool_action" => {
            vec![
                (json!({"do": "comment"}), false),
                (json!({"do": "close"}), true),
            ]
        }
        "run_permission" => vec![
            (json!({"kind": "reject_once"}), false),
            (json!({"kind": "allow_once"}), true),
        ],
        "skill_review" => vec![
            (json!({"decision": "reject"}), false),
            (json!({"decision": "approve"}), true),
        ],
        "t3_action" => vec![
            (json!({"do": "reply"}), false),
            (json!({"do": "stop"}), true),
        ],
        _ => vec![(json!({}), false)],
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The features whose version is above 1, as a sentence.
fn feature_versions() -> String {
    let mut by: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    for (name, v) in blastfurnace_server::FEATURES {
        if *v > 1 {
            by.entry(*v).or_default().push(name);
        }
    }
    if by.is_empty() {
        return "All features are at version 1.\n".into();
    }
    let groups: Vec<String> = by
        .iter()
        .map(|(v, names)| format!("{} (version {v})", and_list(names)))
        .collect();
    wrap(&format!(
        "All features are at version 1, except {}.",
        and_list_str(&groups)
    ))
}

/// The feature names in spec §7.4's table.
fn specified_features(spec: &str) -> BTreeSet<String> {
    let head = "| Feature | What it means | Where |";
    let at = spec.find(head).expect("spec §7.4 has its features table");
    let mut out = BTreeSet::new();
    for line in spec[at..].lines().skip(2) {
        if !line.starts_with('|') {
            break;
        }
        let first = line
            .trim_start_matches('|')
            .split(" | ")
            .next()
            .unwrap_or("");
        out.extend(ticked(first));
    }
    out
}

/// The features specified only in PROTOCOL.md, as a paragraph.
fn features_informative(spec: &str) -> String {
    let specified = specified_features(spec);
    let rest: Vec<&str> = blastfurnace_server::FEATURES
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| !specified.contains(*n))
        .collect();
    wrap(&format!(
        "These features are specified, for now, only in the protocol reference \
         ([docs/protocol/](../protocol/README.md)) and are informative in 1.0: {}.",
        and_list(&rest)
    ))
}

fn card_actions() -> String {
    let mut out =
        String::from("| Action | What a press does | Asks first |\n| --- | --- | --- |\n");
    for a in blastfurnace_proto::CARD_ACTIONS {
        let d = CARD_ACTION_DOCS
            .iter()
            .find(|d| d.action == *a)
            .unwrap_or_else(|| {
                panic!("card action {a} has no row in CARD_ACTION_DOCS (crates/blastfurnace-client/src/generated_docs.rs)")
            });
        out.push_str(&format!("| `{}` | {} | {} |\n", d.action, d.does, d.asks));
    }
    out
}

/// A protocol file: its name, its title, and its `##` sections with anchors.
type ProtocolFile = (String, String, Vec<(String, String)>);

/// The protocol reference's files (`docs/protocol/*.md` but the index),
/// each with its title and its `##` sections and their anchors.
fn protocol_files() -> Vec<ProtocolFile> {
    let dir = root().join("docs/protocol");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md") && n != "README.md")
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let text = read(&format!("docs/protocol/{name}"));
        let mut title = String::new();
        let mut sections = Vec::new();
        for (level, heading, anchor) in headings(&text) {
            match level {
                1 if title.is_empty() => title = heading,
                2 => sections.push((heading, anchor)),
                _ => {}
            }
        }
        out.push((name, title, sections));
    }
    out
}

/// The index of the protocol reference, with links relative to `base`.
fn protocol_index(base: &str) -> String {
    let mut out = String::new();
    for (name, title, sections) in protocol_files() {
        out.push_str(&format!("- [{title}]({base}{name})\n"));
        for (h, a) in sections {
            out.push_str(&format!("  - [{h}]({base}{name}#{a})\n"));
        }
    }
    out
}

/// Every heading outside code blocks: its level, text and GitHub anchor
/// (`-1`, `-2` … on repeats).
fn headings(text: &str) -> Vec<(usize, String, String)> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut fence = false;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with("```") {
            fence = !fence;
        }
        if fence {
            continue;
        }
        let level = line.bytes().take_while(|b| *b == b'#').count();
        if level == 0 || !line[level..].starts_with(' ') {
            continue;
        }
        let heading = line[level + 1..].trim().to_string();
        let slug: String = heading
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || *c == ' ')
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();
        let n = seen.entry(slug.clone()).or_default();
        let anchor = if *n == 0 { slug } else { format!("{slug}-{n}") };
        *n += 1;
        out.push((level, heading, anchor));
    }
    out
}

/// Every file with generated sections, and what each section holds.
fn expected() -> Vec<(&'static str, String)> {
    let spec = read(SPEC);
    let spec = put(&spec, SPEC, "feature-versions", &feature_versions());
    let spec = put(
        &spec,
        SPEC,
        "features-informative",
        &features_informative(&spec),
    );
    let spec = put(&spec, SPEC, "card-actions", &card_actions());
    let index = read(PROTOCOL_INDEX);
    let index = put(
        &index,
        PROTOCOL_INDEX,
        "protocol-index",
        &protocol_index(""),
    );
    let moved = read(PROTOCOL_MOVED);
    let moved = put(
        &moved,
        PROTOCOL_MOVED,
        "protocol-moved",
        &protocol_index("protocol/"),
    );
    let http = put(&read(HTTP_API), HTTP_API, "http-routes", &http_api());
    let actions = put(
        &read(ACTIONS_REF),
        ACTIONS_REF,
        "actions",
        &actions_reference(),
    );
    let mcp = put(&read(MCP_REF), MCP_REF, "mcp-tools", &mcp_tools());
    let mcp = put(&mcp, MCP_REF, "mcp-person-only", &mcp_person_only());
    let mcp = put(&mcp, MCP_REF, "mcp-capabilities", &capability_table());
    vec![
        (SPEC, spec),
        (PROTOCOL_INDEX, index),
        (PROTOCOL_MOVED, moved),
        (HTTP_API, http),
        (ACTIONS_REF, actions),
        (MCP_REF, mcp),
    ]
}

#[test]
fn generated_docs_are_current() {
    let write = std::env::var_os("BLASTFURNACE_WRITE_DOCS").is_some();
    let mut stale = Vec::new();
    for (rel, want) in expected() {
        if read(rel) == want {
            continue;
        }
        if write {
            std::fs::write(root().join(rel), want).unwrap();
        } else {
            stale.push(rel);
        }
    }
    assert!(
        stale.is_empty(),
        "generated sections are out of date in {}; regenerate them with\n  {REGENERATE}",
        stale.join(", ")
    );
}

#[test]
fn card_action_docs_match_the_code() {
    for d in CARD_ACTION_DOCS {
        assert!(
            blastfurnace_proto::CARD_ACTIONS.contains(&d.action),
            "CARD_ACTION_DOCS has {} but CARD_ACTIONS doesn't",
            d.action
        );
        let asks_never = d.asks == "no" || d.asks.starts_with("no;");
        for (params, want) in confirm_cases(d.action) {
            let mut req = params.clone();
            req["action"] = json!(d.action);
            assert_eq!(
                crate::cards::needs_confirming(&req),
                want,
                "{}: a press with {params} should{} ask first",
                d.action,
                if want { "" } else { " not" }
            );
            assert!(
                !(want && asks_never),
                "{}: its row says it never asks, but a press with {params} does",
                d.action
            );
        }
    }
}

/// Feature names in the order the lists keep them: alphabetical, with `_`
/// before `.` (as if it were a space).
fn feature_order(name: &str) -> String {
    name.replace('_', " ")
}

#[test]
fn feature_lists_match() {
    assert_eq!(
        blastfurnace_server::FEATURES,
        crate::CLIENT_FEATURES,
        "FEATURES (server lib.rs) and CLIENT_FEATURES (client lib.rs) must be identical"
    );
    for w in blastfurnace_server::FEATURES.windows(2) {
        assert!(
            feature_order(w[0].0) < feature_order(w[1].0),
            "FEATURES must be sorted (`_` before `.`): {} comes before {}",
            w[0].0,
            w[1].0
        );
    }
    // With the features a host switches on (`open_registration`, `signpost`).
    let all = blastfurnace_server::server_capabilities(&blastfurnace_server::Config {
        name: "docs".into(),
        open_registration: true,
        public_url: String::new(),
        memory_vault: None,
        library_vault: None,
        signpost: true,
        signpost_keys: vec![],
        data_dir: None,
        dht_peers: vec![],
    });
    for f in specified_features(&read(SPEC)) {
        assert!(
            all.features.contains_key(&f),
            "spec §7.4 lists {f}, which the server never offers"
        );
    }
}

#[test]
fn signature_contexts_are_in_the_spec() {
    let spec = read(SPEC);
    let from = spec.find("### 3.5 Signature contexts").unwrap();
    let to = from + spec[from..].find("\n## 4.").unwrap();
    let section = &spec[from..to];
    let documented: BTreeSet<String> = ticked(section)
        .into_iter()
        .filter(|s| is_label(s))
        .collect();
    let mut sources = String::new();
    rust_sources(&root().join("crates"), &mut sources);
    // String literals (`"…"` and `b"…"`) that are labels.
    let mut in_code = BTreeSet::new();
    for (at, _) in sources.match_indices("\"blastfurnace-") {
        let lit = &sources[at + 1..];
        if let Some(end) = lit.find('"') {
            if is_label(&lit[..end]) {
                in_code.insert(lit[..end].to_string());
            }
        }
    }
    for l in &in_code {
        assert!(
            documented.contains(l),
            "{l} is used in the code but missing from spec §3.5"
        );
    }
    for l in &documented {
        assert!(
            sources.contains(l.as_str()),
            "spec §3.5 lists {l}, which no code uses"
        );
    }
}

fn is_label(s: &str) -> bool {
    // `pancake-` labels belong to the shared log format, outside the spec.
    let Some(rest) = s.strip_prefix("blastfurnace-") else {
        return false;
    };
    let Some((name, v)) = rest.rsplit_once("-v") else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !v.is_empty()
        && v.bytes().all(|b| b.is_ascii_digit())
}

fn rust_sources(dir: &Path, out: &mut String) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("generated_docs.rs") {
            out.push_str(&std::fs::read_to_string(&p).unwrap());
            out.push('\n');
        }
    }
}

/// The `code spans` in a piece of Markdown.
fn ticked(s: &str) -> Vec<String> {
    s.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

/// Replaces the body of section `name` in `text`.
fn put(text: &str, file: &str, name: &str, body: &str) -> String {
    let begin = format!("<!-- generated:{name} begin -->\n");
    let end = format!("<!-- generated:{name} end -->");
    let a = text
        .find(&begin)
        .unwrap_or_else(|| panic!("{file} has no {begin}"))
        + begin.len();
    let b = a + text[a..]
        .find(&end)
        .unwrap_or_else(|| panic!("{file} has no {end}"));
    format!("{}{body}{}", &text[..a], &text[b..])
}

/// `a`, `b` and `c`.
fn and_list(names: &[&str]) -> String {
    let ticked: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    and_list_str(&ticked)
}

fn and_list_str(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Wraps a paragraph at 72 columns, with a final newline.
fn wrap(text: &str) -> String {
    let mut out = String::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.len() + 1 + word.len() > 72 {
            out.push_str(&line);
            out.push('\n');
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    out.push_str(&line);
    out.push('\n');
    out
}

// ---- References: the HTTP API, the actions and the MCP tools ----

/// One route of the server: its path, methods and handlers, and the file
/// it is declared in (relative to the server's `src/`).
struct Route {
    path: String,
    methods: Vec<(String, String)>,
    file: String,
}

const METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "head", "options", "any",
];

/// The server's source files, by path relative to its `src/`, sorted.
fn server_sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, std::fs::read_to_string(&p).unwrap()));
            }
        }
    }
    let base = root().join("crates/blastfurnace-server/src");
    let mut out = Vec::new();
    walk(&base, &base, &mut out);
    out.sort();
    out
}

/// The text from `at` (just after an opening parenthesis) to its closing
/// one, skipping string literals.
fn to_close(s: &str, at: usize) -> &str {
    let b = s.as_bytes();
    let (mut depth, mut i, mut quoted) = (1usize, at, false);
    while i < b.len() {
        match b[i] {
            b'\\' if quoted => i += 1,
            b'"' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return &s[at..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    &s[at..]
}

/// The paths of [`http_routes`], for `tests_needs`.
pub(crate) fn route_paths() -> BTreeSet<String> {
    http_routes().into_iter().map(|r| r.path).collect()
}

/// Every `.route("PATH", method(handler)…)` in the server's code (tests
/// left out), sorted by path. Axum keeps its table private, so the
/// routes are read from the source; every route is a string literal.
fn http_routes() -> Vec<Route> {
    let mut out = Vec::new();
    for (file, text) in server_sources() {
        let code = text.split("#[cfg(test)]").next().unwrap_or("");
        for (at, m) in code.match_indices(".route(") {
            let args = to_close(code, at + m.len());
            let rest = args.trim_start();
            let Some(rest) = rest.strip_prefix('"') else {
                panic!("{file}: a route whose path isn't a string literal");
            };
            let end = rest.find('"').unwrap();
            let path = rest[..end].to_string();
            let expr = &rest[end + 1..];
            let mut methods = Vec::new();
            for (i, _) in expr.match_indices('(') {
                let before = &expr[..i];
                let word_at = before
                    .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .map_or(0, |p| p + 1);
                let word = &before[word_at..];
                if !METHODS.contains(&word) {
                    continue;
                }
                let inner = to_close(expr, i + 1).trim();
                let handler = if inner
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
                {
                    inner.rsplit("::").next().unwrap_or(inner).to_string()
                } else {
                    String::new()
                };
                methods.push((word.to_uppercase(), handler));
            }
            assert!(!methods.is_empty(), "{file}: route {path} has no method");
            out.push(Route {
                path,
                methods,
                file: file.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// The first sentence of the `///` comment above `fn name` in `text`.
fn fn_doc(text: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().position(|l| {
        let l = l.trim_start();
        let l = l
            .strip_prefix("pub(crate) ")
            .or_else(|| l.strip_prefix("pub "))
            .unwrap_or(l);
        let l = l.strip_prefix("async ").unwrap_or(l);
        l.strip_prefix("fn ")
            .and_then(|r| r.strip_prefix(name))
            .is_some_and(|r| r.starts_with('(') || r.starts_with('<'))
    })?;
    let mut doc = Vec::new();
    for l in lines[..at].iter().rev() {
        let l = l.trim();
        if l.starts_with("#[") {
            continue;
        }
        match l.strip_prefix("///") {
            Some(d) => doc.push(d.trim()),
            None => break,
        }
    }
    doc.reverse();
    let doc = doc.join(" ");
    let doc = doc.trim();
    if doc.is_empty() {
        return None;
    }
    let first = match doc.find(". ") {
        Some(i) => &doc[..=i],
        None => doc,
    };
    Some(first.to_string())
}

/// Markdown table cell text: no `|`, no raw HTML.
fn cell(s: &str) -> String {
    s.replace('|', "\\|")
        .replace('<', "&lt;")
        .replace('\n', " ")
}

/// A route path with its parameters made alike (`{id}`, `<id>`, `:id` → `*`).
fn route_shape(path: &str) -> String {
    path.trim_end_matches('/')
        .split('/')
        .map(|seg| {
            if seg.starts_with('{') || seg.starts_with('<') || seg.starts_with(':') {
                "*"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A route path's mention in the docs: the file (relative to `docs/`),
/// the heading and anchor of the section, and whether a method
/// (`GET /v1/…`) comes before it.
type Mention = (String, String, String, bool);

/// Where the docs name each route shape: the first section of each file
/// that names it, preferring sections that give it with its method.
fn route_mentions() -> BTreeMap<String, Vec<Mention>> {
    let mut files = vec![SPEC.trim_start_matches("docs/").to_string()];
    files.extend(
        protocol_files()
            .into_iter()
            .map(|(name, ..)| format!("protocol/{name}")),
    );
    let mut out: BTreeMap<String, Vec<Mention>> = BTreeMap::new();
    for file in files {
        let text = read(&format!("docs/{file}"));
        let mut heads = headings(&text).into_iter();
        let mut here = (String::new(), String::new());
        let mut fence = false;
        for line in text.lines() {
            if line.starts_with("```") {
                fence = !fence;
            }
            let level = line.bytes().take_while(|b| *b == b'#').count();
            if !fence && level > 0 && line[level..].starts_with(' ') {
                if let Some((_, h, a)) = heads.next() {
                    here = (h, a);
                }
                continue;
            }
            let b = line.as_bytes();
            for (i, _) in line.match_indices('/') {
                if i > 0 && !matches!(b[i - 1], b' ' | b'`' | b'(' | b'|') {
                    continue;
                }
                let end = line[i..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || "/_-.{}<>:".contains(c)))
                    .map_or(line.len(), |e| i + e);
                let shape = route_shape(&line[i..end]);
                let word = line[..i].trim_end_matches(' ');
                let word = &word[word.rfind([' ', '`', '(', '|']).map_or(0, |p| p + 1)..];
                let method = !word.is_empty()
                    && i > 0
                    && b[i - 1] == b' '
                    && word.bytes().all(|c| c.is_ascii_uppercase() || c == b'/');
                let seen = out.entry(shape).or_default();
                match seen.iter_mut().find(|m| m.0 == file) {
                    Some(m) if method && !m.3 => {
                        *m = (file.clone(), here.0.clone(), here.1.clone(), true)
                    }
                    Some(_) => {}
                    None => seen.push((file.clone(), here.0.clone(), here.1.clone(), method)),
                }
            }
        }
    }
    out
}

fn http_api() -> String {
    let sources: BTreeMap<String, String> = server_sources().into_iter().collect();
    let mentions = route_mentions();
    let mut out = String::from(
        "| Path | Method: handler | Described in | Declared in |\n| --- | --- | --- | --- |\n",
    );
    for r in http_routes() {
        let src = &sources[&r.file];
        let methods: Vec<String> = r
            .methods
            .iter()
            .map(|(m, h)| {
                if h.is_empty() {
                    m.clone()
                } else {
                    format!("{m}: `{h}`")
                }
            })
            .collect();
        let mut described: Vec<String> = mentions
            .get(&route_shape(&r.path))
            .map(|v| {
                let with_method = v.iter().any(|m| m.3);
                v.iter()
                    .filter(|m| m.3 || !with_method)
                    .take(3)
                    .map(|(file, head, anchor, _)| {
                        let label = if head.is_empty() {
                            file.clone()
                        } else {
                            head.replace('`', "")
                        };
                        if anchor.is_empty() {
                            format!("[{}](../{file})", cell(&label))
                        } else {
                            format!("[{}](../{file}#{anchor})", cell(&label))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if described.is_empty() {
            described = r
                .methods
                .iter()
                .filter(|(_, h)| !h.is_empty())
                .filter_map(|(_, h)| fn_doc(src, h))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|d| cell(&d))
                .collect();
        }
        out.push_str(&format!(
            "| `{}` | {} | {} | [{}](../../crates/blastfurnace-server/src/{}) |\n",
            r.path,
            methods.join("<br>"),
            described.join("<br>"),
            r.file,
            r.file
        ));
    }
    out
}

/// An action's description split into its parameters (`{…}`) and the rest.
fn split_about(about: &str) -> (String, String) {
    if !about.starts_with('{') {
        return (String::new(), about.to_string());
    }
    let mut depth = 0;
    for (i, c) in about.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let rest = about[i + 1..].trim_start_matches(':').trim();
                    return (about[..=i].to_string(), rest.to_string());
                }
            }
            _ => {}
        }
    }
    (String::new(), about.to_string())
}

/// What an action can do, with what a parameter adds.
fn capabilities(action: &str) -> String {
    let mut out: Vec<String> = crate::capability::of(action)
        .iter()
        .map(|c| format!("`{}`", c.name()))
        .collect();
    for (_, p, c) in crate::capability::PARAMS
        .iter()
        .filter(|(a, _, _)| *a == action)
    {
        out.push(format!("`{}` with `{p}`", c.name()));
    }
    out.join("<br>")
}

/// What an MCP connection needs to be given to use an action.
fn needs(action: &str) -> String {
    use crate::capability::Permission;
    let mut out: Vec<String> = vec![];
    for c in crate::capability::of(action) {
        if c.permission() == Permission::Grant || c.local_grant() {
            out.push(format!("`{}`", c.name()));
        }
    }
    out.join(" and ")
}

fn capability_table() -> String {
    use crate::capability::{Cap, Permission};
    let mut out = String::from(
        "| Capability | What it covers | Over MCP | Actions |\n| --- | --- | --- | --- |\n",
    );
    for c in Cap::ALL {
        let n = crate::ACTIONS
            .iter()
            .filter(|(_, _, caps)| caps.contains(c))
            .count();
        let how = match c.permission() {
            Permission::Scoped => "scoped: always, in the connection's spaces",
            Permission::Grant => "explicit grant",
            Permission::Denied if c.local_grant() => {
                "denied; a person may grant it to `blastfurnace mcp` on their own computer, never on a server"
            }
            Permission::Denied => "denied",
        };
        out.push_str(&format!(
            "| `{}` | {} | {how} | {n} |\n",
            c.name(),
            c.words()
        ));
    }
    out
}

fn params_cell(params: &str) -> String {
    if params.is_empty() {
        String::new()
    } else {
        format!("`{}`", params.replace('|', "\\|"))
    }
}

fn actions_reference() -> String {
    let mut out = String::from(
        "| Action | Parameters | What it does | Capabilities |\n| --- | --- | --- | --- |\n",
    );
    for (a, about, _) in crate::ACTIONS {
        let (params, rest) = split_about(about);
        out.push_str(&format!(
            "| `{a}` | {} | {} | {} |\n",
            params_cell(&params),
            cell(&rest),
            capabilities(a)
        ));
    }
    out
}

fn mcp_tools() -> String {
    let scoped: BTreeSet<String> = crate::mcp::tools_for(Some("s_docs"))
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    let mut out = String::from(
        "| Tool | Parameters | What it does | Needs granting | Hints | One workspace | On `/mcp` |\n| --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for t in crate::mcp::tools() {
        let name = t["name"].as_str().unwrap();
        let (params, rest) = split_about(t["description"].as_str().unwrap_or(""));
        let mut hints = Vec::new();
        if t["annotations"]["readOnlyHint"] == true {
            hints.push("read-only");
        }
        if t["annotations"]["destructiveHint"] == true {
            hints.push("destructive");
        }
        let local = crate::capability::local_only(name);
        let remote = if local.contains(&None) {
            "no (this computer's)".to_string()
        } else if local.is_empty() {
            "yes".to_string()
        } else {
            let ps: Vec<String> = local
                .iter()
                .filter_map(|p| p.map(|p| format!("`{p}`")))
                .collect();
            format!("yes, without {}", ps.join(" or "))
        };
        out.push_str(&format!(
            "| `{name}` | {} | {} | {} | {} | {} | {remote} |\n",
            params_cell(&params),
            cell(&rest),
            needs(name),
            hints.join(", "),
            if scoped.contains(name) { "yes" } else { "no" },
        ));
    }
    out
}

fn mcp_person_only() -> String {
    let mut names: Vec<&str> = crate::ACTIONS
        .iter()
        .map(|(a, _, _)| *a)
        .filter(|a| crate::capability::never(a))
        .collect();
    names.sort_unstable();
    wrap(&format!("{}.", and_list(&names)))
}
