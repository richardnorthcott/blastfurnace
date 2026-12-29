// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What agents may change through a remote MCP server (feature
//! `mcp.changes`).
//!
//! Each server added to a space has a rule: `allow` passes every call on,
//! `read` only tools the MCP server itself marks as reading
//! (`annotations.readOnlyHint: true`), and `ask` those, and any other tool
//! once the person whose sign-in the connection uses says yes to that very
//! call. A tool that says nothing about itself counts as one that changes
//! things. The marks are read by this server from the MCP server, never
//! taken from the agent.
//!
//! A yes is for one tool with the same arguments, in one run, once, for ten
//! minutes. The connection acts with one person's rights, so only that
//! person gives it: running the space, or being in it, isn't enough. The
//! MCP server's own approvals still come after.

use crate::{auth, blocking, db, workflow, ApiError, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, CommentKind, Op};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mcp_asks(
    id TEXT PRIMARY KEY,
    mcp TEXT NOT NULL,
    space TEXT NOT NULL,
    run TEXT NOT NULL,
    post TEXT NOT NULL,
    tool TEXT NOT NULL,
    digest TEXT NOT NULL,
    person TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    asked_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    answered_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_mcp_asks_run ON srv_mcp_asks(run, digest);
"#;

/// How long a question waits, and how long a yes is good for.
const LASTS: i64 = 10 * 60_000;
/// How long a call waits for the answer before it says to call again.
const HOLD: Duration = Duration::from_secs(if cfg!(debug_assertions) { 3 } else { 45 });
/// Questions one run may put to someone.
const PER_RUN: i64 = 20;
/// How long the tools' marks are kept before they're read again.
pub(crate) const MARKS_LAST: i64 = 5 * 60_000;
/// The longest arguments someone can be shown whole.
const MAX_SHOWN: usize = 4000;

/// What passes when not every call does: MCP's own methods that only read.
const READS: &[&str] = &[
    "completion/complete",
    "initialize",
    "ping",
    "prompts/get",
    "prompts/list",
    "resources/list",
    "resources/read",
    "resources/templates/list",
    "server/discover",
    "tools/list",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rule {
    Read,
    Ask,
    Allow,
}

impl Rule {
    pub fn parse(t: &str) -> Result<Rule> {
        Ok(match t {
            "read" => Rule::Read,
            "ask" => Rule::Ask,
            "allow" => Rule::Allow,
            _ => bail!("invalid: changes is read, ask or allow"),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Rule::Read => "read",
            Rule::Ask => "ask",
            Rule::Allow => "allow",
        }
    }
}

/// The rule of server `id`, and the person whose sign-in it uses. A rule
/// that can't be read is the strictest.
pub(crate) fn of(s: &Store, id: &str) -> Result<(Rule, String)> {
    let (rule, person): (String, String) = s.conn().query_row(
        "SELECT changes, COALESCE(signed_by, created_by) FROM srv_mcp WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((Rule::parse(&rule).unwrap_or(Rule::Read), person))
}

/// Questions go on the run's post, signed by the server's own account.
pub(crate) fn can_ask(srv: &Server, s: &Store, space: &str) -> Result<()> {
    ensure!(
        s.space_e2ee(space)? != Some(true),
        "invalid: the server can't write in an encrypted space, so it can't ask there"
    );
    ensure!(
        s.role(space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first; it asks on the post"
    );
    Ok(())
}

/// Sets the rule. Any space admin makes it stricter; only the person whose
/// sign-in it is lets agents do more with it.
pub(crate) fn set(srv: &Server, s: &Store, actor: &str, id: &str, rule: Rule) -> Result<Value> {
    let space = crate::mcp::space_of(s, id)?;
    ensure!(
        crate::mcp::can_manage(s, &space, actor)?,
        "forbidden: space admins change MCP servers"
    );
    let (now, person) = of(s, id)?;
    ensure!(
        (rule as u8) <= (now as u8) || person == actor,
        "forbidden: only the person whose sign-in this uses can let agents change more with it"
    );
    if rule == Rule::Ask {
        can_ask(srv, s, &space)?;
    }
    s.conn().execute(
        "UPDATE srv_mcp SET changes = ?2 WHERE id = ?1",
        params![id, rule.name()],
    )?;
    if rule != Rule::Ask {
        // A yes given before doesn't outlive the rule it was given under.
        drop_asks(s, id)?;
    }
    db::audit(s, actor, "mcp_changes", &format!("{id} {}", rule.name()))?;
    Ok(json!({"ok": true, "changes": rule.name()}))
}

/// Ends the questions and unused answers of a server.
pub(crate) fn drop_asks(s: &Store, id: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_mcp_asks SET state = 'dropped' WHERE mcp = ?1 AND state IN ('pending', 'approved')",
        [id],
    )?;
    Ok(())
}

/// What to do with a message for a server that doesn't allow everything.
#[derive(Debug, PartialEq)]
pub(crate) enum Message {
    Pass,
    /// A tool, which passes if it only reads.
    Tool(String),
}

/// Looks at one JSON-RPC message, and takes out what an agent mustn't say
/// in a person's place.
pub(crate) fn look(m: &mut Value) -> Result<Message> {
    ensure!(
        m.is_object(),
        "invalid: one JSON-RPC message at a time for this MCP server"
    );
    // An answer to a question the MCP server put to its user.
    let method = m["method"]
        .as_str()
        .context("forbidden: an agent can't answer for a person here")?
        .to_string();
    if method == "tools/call" {
        let name = m["params"]["name"].as_str().unwrap_or("").to_string();
        ensure!(!name.is_empty(), "invalid: no tool named");
        // Answers to questions the MCP server asked of its user.
        if let Some(p) = m["params"].as_object_mut() {
            p.remove("inputResponses");
        }
        return Ok(Message::Tool(name));
    }
    if method == "initialize" {
        if let Some(c) = m["params"]["capabilities"].as_object_mut() {
            c.remove("elicitation");
            c.remove("sampling");
        }
    }
    ensure!(
        READS.contains(&method.as_str()) || method.starts_with("notifications/"),
        "forbidden: agents can only read through this MCP server, and {method} may do more"
    );
    Ok(Message::Pass)
}

/// The tools marked as reading only. A name listed twice counts only if
/// each says so.
pub(crate) fn marked(tools: &[Value]) -> Vec<String> {
    let reads = |t: &Value| t["annotations"]["readOnlyHint"] == true;
    let mut out: Vec<String> = tools
        .iter()
        .filter(|t| reads(t))
        .filter_map(|t| t["name"].as_str())
        .filter(|n| tools.iter().all(|t| t["name"] != *n || reads(t)))
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A tool's answer in words, as the agent gets it.
pub(crate) fn told(id: &Value, text: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}], "isError": true}})
}

pub(crate) fn read_only(name: &str, tool: &str) -> String {
    format!("Nothing was done: agents can only read through {name} here, and {tool} may change something. Say what you would change and why, so that a person can do it.")
}

/// The same value has the same text, whatever order its keys came in.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .iter()
                .map(|k| format!("{}:{}", json!(k), canonical(&o[*k])))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        Value::Array(a) => {
            let inner: Vec<String> = a.iter().map(canonical).collect();
            format!("[{}]", inner.join(","))
        }
        v => v.to_string(),
    }
}

/// `v` for a person to read: nothing in it hides or reorders the rest.
fn shown(v: &Value) -> String {
    let mut out = String::new();
    for ch in serde_json::to_string_pretty(v).unwrap_or_default().chars() {
        let odd = (ch.is_control() && ch != '\n')
            || matches!(ch as u32, 0xAD | 0x61C | 0x180E | 0x200B..=0x200F | 0x2028..=0x202E
                | 0x2060..=0x206F | 0xFE00..=0xFE0F | 0xFEFF | 0xE0000..=0xE0FFF);
        match (odd, ch) {
            (true, c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            // Nothing closes the code block it is in.
            (_, '`') => out.push_str("\\u{60}"),
            (_, c) => out.push(c),
        }
    }
    out
}

/// One call that needs a yes.
pub(crate) struct Call<'a> {
    pub mcp: &'a str,
    pub name: &'a str,
    pub run: &'a str,
    /// Who makes the call for the run.
    pub account: &'a str,
    pub tool: &'a str,
    pub arguments: &'a Value,
}

impl Call<'_> {
    fn digest(&self) -> String {
        hex::encode(Sha256::digest(
            canonical(&json!([self.mcp, self.tool, self.arguments])).as_bytes(),
        ))
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Said yes to, and taken for this call: `ask` is its id.
    Go(String),
    Wait,
    No(String),
}

fn handle(s: &Store, account: &str) -> String {
    s.person(account).map(|p| p.handle).unwrap_or_default()
}

/// Where a call stands: takes the yes if there is one, or asks.
fn step(srv: &Server, s: &mut Store, c: &Call) -> Result<Step> {
    s.tools_up()?;
    let now = now_ms();
    let (rule, person) = of(s, c.mcp)?;
    ensure!(
        rule == Rule::Ask,
        "forbidden: the rule for this MCP server changed"
    );
    // Nor does a yes outlive the run, or the Apprentice's use of the server.
    crate::mcp::allowed(s, c.account, c.mcp, Some(c.run))?;
    let digest = c.digest();
    // The yes must still come from whoever the connection acts as.
    let last: Option<(String, String, i64)> = s
        .conn()
        .query_row(
            "SELECT id, state, expires_at FROM srv_mcp_asks
             WHERE run = ?1 AND digest = ?2 AND person = ?3
             ORDER BY asked_at DESC, rowid DESC LIMIT 1",
            params![c.run, digest, person],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let who = handle(s, &person);
    if !crate::mcp::can_manage(s, &crate::mcp::space_of(s, c.mcp)?, &person)? {
        return Ok(Step::No(format!(
            "Nothing was done: {} uses the sign-in of @{who}, who no longer runs this space. A space admin has to sign in to it again.",
            c.name
        )));
    }
    match last {
        Some((id, state, until)) if state == "approved" && until > now => {
            let n = s.conn().execute(
                "UPDATE srv_mcp_asks SET state = 'used' WHERE id = ?1 AND state = 'approved'",
                [&id],
            )?;
            ensure!(n == 1, "invalid: that yes was used already");
            return Ok(Step::Go(id));
        }
        Some((_, state, until)) if state == "pending" && until > now => return Ok(Step::Wait),
        // Nobody was there. It is said once, so that an agent that keeps
        // calling doesn't put the same question on the post again and again.
        Some((id, state, _)) if state == "pending" => {
            s.conn().execute(
                "UPDATE srv_mcp_asks SET state = 'lapsed' WHERE id = ?1",
                [&id],
            )?;
            return Ok(Step::No(format!(
                "Nothing was done: @{who} didn't answer within 10 minutes. Say what you would change and why, and leave it. Ask again only when a person tells you to."
            )));
        }
        Some((_, state, _)) if state == "declined" => {
            return Ok(Step::No(format!(
                "Nothing was done: @{who} said no to {}. Don't ask for it again in this run.",
                c.tool
            )))
        }
        _ => {}
    }
    let asked: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_mcp_asks WHERE run = ?1",
        [c.run],
        |r| r.get(0),
    )?;
    if asked >= PER_RUN {
        return Ok(Step::No(format!(
            "Nothing was done: this run has asked for {PER_RUN} changes, which is the most it may."
        )));
    }
    let text = blastfurnace_proto::firewall::redact(&shown(c.arguments)).0;
    if text.len() > MAX_SHOWN {
        return Ok(Step::No(
            "Nothing was done: these arguments are too long to show someone. Make a smaller change."
                .into(),
        ));
    }
    let (space, post, agent): (String, String, String) = s.conn().query_row(
        "SELECT space, post, agent FROM runs WHERE id = ?1",
        [c.run],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let id = new_id("ma");
    let agent = handle(s, &agent);
    let tool = shown(&json!(c.tool));
    let field = |label: &str, value: &str| CardField {
        label: label.into(),
        value: value.chars().take(120).collect(),
    };
    let button = |bid: &str, label: &str, yes: bool| CardAction {
        id: bid.into(),
        label: label.into(),
        action: "mcp_answer".into(),
        params: json!({"ask": id, "approve": yes}),
    };
    let card = Card {
        kind: "mcp_change".into(),
        title: format!("@{agent} asks to make a change")
            .chars()
            .take(100)
            .collect(),
        fields: vec![
            field("Through", c.name),
            field("Tool", &tool),
            field("Answers", &format!("@{who}")),
        ],
        actions: vec![
            button("approve", "Allow once", true),
            button("decline", "Don't allow", false),
        ],
    };
    let body = format!(
        "@{who} @{agent} asks to use {tool} through {}, with your sign-in there. Only you can answer, within 10 minutes. It may change something that can't be undone.\n\n```\n{text}\n```",
        c.name.replace(['`', '@', '\n'], " ")
    );
    say(
        srv,
        s,
        &space,
        &post,
        body,
        CommentKind::Comment,
        Some(card),
    )?;
    s.conn().execute(
        "INSERT INTO srv_mcp_asks(id, mcp, space, run, post, tool, digest, person, asked_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![id, c.mcp, space, c.run, post, c.tool, digest, person, now, now + LASTS],
    )?;
    Ok(Step::Wait)
}

fn say(
    srv: &Server,
    s: &mut Store,
    space: &str,
    post: &str,
    body: String,
    kind: CommentKind,
    card: Option<Card>,
) -> Result<()> {
    srv.wf_apply(
        s,
        space,
        Op::CommentCreate {
            comment: new_id("c"),
            post: post.to_string(),
            parent: None,
            body,
            comment_kind: kind,
            anchor: None,
            card,
        },
    )
}

/// Asks for a call, and waits a while for the answer.
pub(crate) async fn permission(
    srv: &Shared,
    mcp: &str,
    name: &str,
    (account, run): (&str, &str),
    tool: &str,
    arguments: &Value,
) -> Result<Step, ApiError> {
    let until = tokio::time::Instant::now() + HOLD;
    let mut first = true;
    loop {
        let (s2, m, n, by, r, t, a) = (
            srv.clone(),
            mcp.to_string(),
            name.to_string(),
            account.to_string(),
            run.to_string(),
            tool.to_string(),
            arguments.clone(),
        );
        let now = blocking(move || {
            s2.with_store(|s| {
                step(
                    &s2,
                    s,
                    &Call {
                        mcp: &m,
                        name: &n,
                        run: &r,
                        account: &by,
                        tool: &t,
                        arguments: &a,
                    },
                )
            })
        })
        .await?;
        if now != Step::Wait {
            return Ok(now);
        }
        if first {
            srv.notify_pub();
            first = false;
        }
        if tokio::time::Instant::now() >= until {
            return Ok(Step::No(format!(
                "Nothing was done yet: {tool} waits for a person's yes, asked for on the post. Call it again with the same arguments to go on waiting."
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The MCP server's own question for its owner, in words an agent can pass
/// on: a page to open first (`URLElicitationRequiredError`, or an answer
/// that wants input). `None` when it did something, or may have.
pub(crate) fn owner_first(m: &Value) -> Option<String> {
    let items = match m["error"]["code"].as_i64() {
        Some(-32042) => m["error"]["data"]["elicitations"].as_array().cloned(),
        _ if m["result"]["resultType"] == "input_required" => {
            m["result"]["inputRequests"].as_object().map(|o| {
                o.values()
                    .map(|v| v.get("params").unwrap_or(v).clone())
                    .collect()
            })
        }
        _ => return None,
    };
    let mut t = String::from(
        "Nothing has run yet: the owner has to answer first, on a page of theirs. Give them this link, and call again with the same arguments once they have.",
    );
    for i in items.iter().flatten().take(3) {
        for k in ["message", "url"] {
            if let Some(x) = i[k].as_str() {
                t.push_str("\n\n");
                t.extend(x.chars().take(600));
            }
        }
    }
    Some(t)
}

/// The same said in plain text, as FrontierStack does for an assistant that
/// can't open a page.
pub(crate) fn says_nothing_ran(m: &Value) -> bool {
    m["result"]["isError"] == true
        && m["result"]["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("Nothing has run yet"))
}

/// The sign-in a yes is for, as it is now: waiting for the yes takes a
/// while, and someone else may have signed in meanwhile.
pub(crate) fn secret_for(s: &Store, ask: &str) -> Result<String> {
    s.conn()
        .query_row(
            "SELECT m.secret FROM srv_mcp m JOIN srv_mcp_asks a ON a.mcp = m.id
             WHERE a.id = ?1 AND a.person = COALESCE(m.signed_by, m.created_by)",
            [ask],
            |r| r.get(0),
        )
        .optional()?
        .context("forbidden: someone else signed in to this MCP server meanwhile")
}

/// What an agent is told when a change was sent and no answer came back.
pub(crate) fn unknown(tool: &str) -> String {
    format!("No answer came back, so {tool} may or may not have been done. Look at how things stand before you ask for it again, and say that you don't know.")
}

/// Gives a yes back when the MCP server did nothing with the call.
pub(crate) fn give_back(s: &Store, ask: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_mcp_asks SET state = 'approved' WHERE id = ?1 AND state = 'used'",
        [ask],
    )?;
    Ok(())
}

/// A person's answer, once.
fn answer(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    id: &str,
    yes: bool,
    from_card: Option<&str>,
) -> Result<Value> {
    type Row = (String, String, String, String, String, String, i64);
    let (mcp, space, post, tool, person, state, until): Row = s
        .conn()
        .query_row(
            "SELECT mcp, space, post, tool, person, state, expires_at FROM srv_mcp_asks WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?
        .context("not found")?;
    ensure!(s.role(&space, actor)?.is_some(), "not found");
    ensure!(
        from_card.is_none_or(|p| p == post),
        "forbidden: this button isn't on the question it answers"
    );
    let (rule, now_person) = of(s, &mcp).context("invalid: that MCP server was removed")?;
    ensure!(
        actor == person && person == now_person && !s.person(actor)?.agent,
        "forbidden: only the person whose sign-in this uses answers"
    );
    ensure!(state == "pending", "invalid: this was {state} already");
    let now = now_ms();
    ensure!(
        now < until,
        "invalid: nobody answered in 10 minutes, so it was dropped"
    );
    if yes {
        s.tools_up()?;
        ensure!(
            rule == Rule::Ask,
            "invalid: agents can no longer ask for changes here"
        );
        ensure!(
            workflow::can_manage(s, &space, actor)?,
            "forbidden: you no longer run this space"
        );
    }
    let n = s.conn().execute(
        "UPDATE srv_mcp_asks SET state = ?2, answered_at = ?3, expires_at = ?4 WHERE id = ?1 AND state = 'pending'",
        params![
            id,
            if yes { "approved" } else { "declined" },
            now,
            now + LASTS
        ],
    )?;
    ensure!(n == 1, "invalid: this was answered already");
    db::audit(
        s,
        actor,
        if yes {
            "mcp_change_approved"
        } else {
            "mcp_change_declined"
        },
        &format!("{id} {mcp} {tool}"),
    )?;
    let body = format!(
        "@{} {} {}.",
        handle(s, actor),
        if yes { "allowed once:" } else { "didn't allow" },
        shown(&json!(tool))
    );
    say(srv, s, &space, &post, body, CommentKind::System, None)?;
    Ok(json!({"ask": id, "approved": yes}))
}

#[derive(Deserialize)]
pub(crate) struct AnswerB {
    approve: bool,
    #[serde(default)]
    post: Option<String>,
}

pub(crate) async fn answer_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<AnswerB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if a.device == "admin-key" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: a person answers this".into(),
        ));
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| answer(&s2, s, &a.account, &id, b.approve, b.post.as_deref()))
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
pub(crate) struct SetB {
    changes: String,
}

pub(crate) async fn set_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SetB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| set(&srv, s, &a.account, &id, Rule::parse(&b.changes)?))
        })
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tools_marked_as_reading_count() {
        let t = |n: &str, a: Value| json!({"name": n, "annotations": a});
        let tools = [
            t("health", json!({"readOnlyHint": true})),
            t("restart", json!({"readOnlyHint": false})),
            t("odd", json!({"readOnlyHint": "true"})),
            json!({"name": "plain"}),
            t("twice", json!({"readOnlyHint": true})),
            t("twice", json!({"destructiveHint": true})),
        ];
        assert_eq!(marked(&tools), ["health"]);
    }

    #[test]
    fn what_passes_unasked() {
        let mut m = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "capabilities": {"elicitation": {"url": {}}, "sampling": {}, "roots": {}}}});
        assert_eq!(look(&mut m).unwrap(), Message::Pass);
        assert_eq!(m["params"]["capabilities"], json!({"roots": {}}));
        let mut call = json!({"id": 1, "method": "tools/call", "params": {"name": "x", "inputResponses": {"a": {}}}});
        assert_eq!(look(&mut call).unwrap(), Message::Tool("x".into()));
        assert_eq!(call["params"], json!({"name": "x"}));
        for mut bad in [
            json!([{"method": "tools/call", "params": {"name": "x"}}]),
            json!({"id": 1, "result": {"action": "accept"}}),
            json!({"id": 1, "method": "Tools/Call"}),
            json!({"id": 1, "method": "tasks/cancel"}),
            json!({"id": 1, "method": "tools/call"}),
            Value::Null,
        ] {
            assert!(look(&mut bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_same_call_and_nothing_hidden_in_it() {
        let a: Value = serde_json::from_str(r#"{"b": 1, "a": {"d": [1, 2], "c": null}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a": {"c": null, "d": [1, 2]}, "b": 1}"#).unwrap();
        assert_eq!(canonical(&a), canonical(&b));
        assert_ne!(canonical(&a), canonical(&json!({"b": "1"})));
        let t = shown(&json!({"service": "web\u{202e}x```\u{200b}"}));
        assert!(!t.contains('`') && !t.contains('\u{202e}') && !t.contains('\u{200b}'));
    }

    #[test]
    fn a_page_for_the_owner_comes_first() {
        let m = json!({"error": {"code": -32042, "data": {"elicitations": [
            {"message": "Code ABC123", "url": "https://example.com/a"}]}}});
        let t = owner_first(&m).unwrap();
        assert!(t.contains("ABC123") && t.contains("https://example.com/a"));
        assert!(owner_first(&json!({"error": {"code": -32000}})).is_none());
        assert!(owner_first(&json!({"result": {"isError": true}})).is_none());
    }
}
