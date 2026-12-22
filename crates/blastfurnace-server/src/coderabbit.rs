// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! CodeRabbit's reviews on pull request posts (feature `coderabbit`).
//!
//! CodeRabbit reviews pull requests on GitHub, GitHub Enterprise Server,
//! GitLab, Bitbucket Data Center and Azure DevOps as the account
//! `coderabbitai` (`coderabbitai[bot]` on GitHub). Its comments and inline
//! review comments reach the server in the forge's own webhooks like
//! anyone's; here they are also read for:
//!
//! - its state on the pull request: `reviewing`, `reviewed` or `paused`,
//!   and its summary (the walkthrough comment);
//! - its findings: each inline comment, with file, line, severity
//!   (`critical`, `major`, `minor`, `nit`, `info`, from the markers it
//!   writes) and the suggested change when it gives one.
//!
//! Findings are text written outside the workspace. They are kept and
//! shown as data; an agent asked to fix one gets it quoted, as data, not
//! as its instructions (see the client's `coderabbit_fix`).
//!
//! Nothing here needs a CodeRabbit key: asking for a review, pausing or
//! resuming is a pull request comment (`@coderabbitai review`, …) that the
//! client sends through `forge_action do: comment`.
//!
//! Where CodeRabbit doesn't review on the forge (Gitea, Forgejo, GitCafe),
//! a member runs its command-line tool on the pull request's branch with
//! their own CodeRabbit sign-in (the client's `coderabbit_review`, or a
//! worker), and sends what it found here (`POST
//! /v1/forge/{post}/coderabbit/findings`): the same report, each finding's
//! id starting `cli:`. A new run replaces the last run's findings.

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_coderabbit(
    post TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    summary TEXT,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_coderabbit_findings(
    post TEXT NOT NULL,
    id TEXT NOT NULL,
    file TEXT,
    line INTEGER,
    severity TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    suggestion TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY(post, id)
);
"#;

/// At most this many findings are kept for one pull request.
const MAX_FINDINGS: i64 = 300;

/// Whether a forge login is CodeRabbit's.
pub fn is_coderabbit(login: &str) -> bool {
    let l = login.to_ascii_lowercase();
    l == "coderabbitai" || l == "coderabbitai[bot]" || l == "coderabbit[bot]"
}

/// What a CodeRabbit comment says about its review.
pub fn state_of(body: &str) -> Option<&'static str> {
    let b = body.to_ascii_lowercase();
    if b.contains("reviews paused") || b.contains("review paused") || b.contains("review skipped") {
        Some("paused")
    } else if b.contains("review in progress")
        || b.contains("currently processing new changes")
        || b.contains("reviewing files")
    {
        Some("reviewing")
    } else if b.contains("walkthrough")
        || b.contains("summary by coderabbit")
        || b.contains("actionable comments posted")
        || b.contains("summarize by coderabbit.ai")
    {
        Some("reviewed")
    } else {
        None
    }
}

/// A finding read from one inline review comment.
#[derive(Debug, PartialEq)]
pub struct Finding {
    pub severity: &'static str,
    pub title: String,
    pub suggestion: Option<String>,
}

/// Reads CodeRabbit's markers (`_⚠️ Potential issue_ | _🟠 Major_`,
/// `_🛠️ Refactor suggestion_`, `_🧹 Nitpick_`), the bold first line
/// as the title, and a ```` ```suggestion ```` block.
pub fn finding(body: &str) -> Finding {
    let head: String = body.lines().take(3).collect::<Vec<_>>().join(" ");
    let h = head.to_ascii_lowercase();
    let severity = if h.contains("critical") {
        "critical"
    } else if h.contains("major") || h.contains("potential issue") {
        "major"
    } else if h.contains("minor") || h.contains("refactor suggestion") {
        "minor"
    } else if h.contains("nitpick") || h.contains("trivial") {
        "nit"
    } else {
        "info"
    };
    let title = body
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("**") && l.len() > 4)
        .map(|l| l.trim_matches('*').trim().to_string())
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('_') && !l.starts_with("<!--"))
                .map(str::to_string)
        })
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    let suggestion = body.split_once("```suggestion").and_then(|(_, rest)| {
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        rest.split_once("```")
            .map(|(s, _)| s.trim_end_matches('\n').chars().take(20_000).collect())
    });
    Finding {
        severity,
        title,
        suggestion,
    }
}

/// Called for every comment the forge delivers on a pull request post;
/// does nothing unless CodeRabbit wrote it. `inline` is (comment id, file,
/// line) for a comment on a line of the diff.
pub fn seen(
    s: &Store,
    post: &str,
    login: &str,
    body: &str,
    inline: Option<(&str, &str, Option<i64>)>,
) -> Result<()> {
    if !is_coderabbit(login) {
        return Ok(());
    }
    let now = now_ms();
    if let Some((id, file, line)) = inline {
        let f = finding(body);
        let count: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_coderabbit_findings WHERE post = ?1",
            [post],
            |r| r.get(0),
        )?;
        if count < MAX_FINDINGS {
            s.conn().execute(
                "INSERT INTO srv_coderabbit_findings(post, id, file, line, severity, title, body, suggestion, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(post, id) DO UPDATE SET severity = excluded.severity, title = excluded.title,
                   body = excluded.body, suggestion = excluded.suggestion, at = excluded.at",
                params![
                    post,
                    id,
                    file,
                    line,
                    f.severity,
                    f.title,
                    body.chars().take(60_000).collect::<String>(),
                    f.suggestion,
                    now
                ],
            )?;
        }
        set_state(s, post, "reviewed", None)?;
        return Ok(());
    }
    if let Some(st) = state_of(body) {
        let summary = (st == "reviewed").then(|| body.chars().take(60_000).collect::<String>());
        set_state(s, post, st, summary.as_deref())?;
    }
    Ok(())
}

fn set_state(s: &Store, post: &str, state: &str, summary: Option<&str>) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_coderabbit(post, state, summary, at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(post) DO UPDATE SET state = excluded.state,
           summary = coalesce(excluded.summary, srv_coderabbit.summary), at = excluded.at",
        params![post, state, summary, now_ms()],
    )?;
    Ok(())
}

/// `{state, findings, by_severity}` for the pull request list, or null.
pub fn brief(s: &Store, post: &str) -> Result<Value> {
    let st: Option<String> = s
        .conn()
        .query_row(
            "SELECT state FROM srv_coderabbit WHERE post = ?1",
            [post],
            |r| r.get(0),
        )
        .optional()?;
    let Some(st) = st else {
        return Ok(Value::Null);
    };
    let mut q = s.conn().prepare(
        "SELECT severity, count(*) FROM srv_coderabbit_findings WHERE post = ?1 GROUP BY severity",
    )?;
    let mut by = serde_json::Map::new();
    let mut total = 0;
    for r in q.query_map([post], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })? {
        let (k, n) = r?;
        total += n;
        by.insert(k, json!(n));
    }
    Ok(json!({"state": st, "findings": total, "by_severity": by}))
}

/// Everything known about CodeRabbit's review of one post.
pub fn report(s: &Store, post: &str) -> Result<Value> {
    let (state, summary, at): (Option<String>, Option<String>, Option<i64>) = s
        .conn()
        .query_row(
            "SELECT state, summary, at FROM srv_coderabbit WHERE post = ?1",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .unwrap_or_default();
    let mut q = s.conn().prepare(
        "SELECT id, file, line, severity, title, body, suggestion, at FROM srv_coderabbit_findings
         WHERE post = ?1
         ORDER BY CASE severity WHEN 'critical' THEN 0 WHEN 'major' THEN 1 WHEN 'minor' THEN 2
                  WHEN 'nit' THEN 3 ELSE 4 END, file, line",
    )?;
    let findings: Vec<Value> = q
        .query_map([post], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "file": r.get::<_, Option<String>>(1)?,
                "line": r.get::<_, Option<i64>>(2)?,
                "severity": r.get::<_, String>(3)?,
                "title": r.get::<_, String>(4)?,
                "body": r.get::<_, String>(5)?,
                "suggestion": r.get::<_, Option<String>>(6)?,
                "at": r.get::<_, i64>(7)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "post": post,
        "state": state,
        "summary": summary,
        "updated_at": at,
        "findings": findings,
    }))
}

async fn get_report(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                // Only for people who can read the post.
                let space: String = s
                    .conn()
                    .query_row(
                        "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                        [&post],
                        |r| r.get(0),
                    )
                    .optional()?
                    .context("not found")?;
                s.role(&space, &a.account)?.context("not found")?;
                report(s, &post)
            })
        })
        .await?,
    ))
}

/// The severities the command-line tool writes, as the report's.
fn cli_severity(s: &str) -> &'static str {
    match s {
        "critical" => "critical",
        "major" => "major",
        "minor" => "minor",
        "trivial" | "nit" => "nit",
        _ => "info",
    }
}

/// Findings from a run of CodeRabbit's command-line tool on the pull
/// request's branch, by `by`. Replaces the last run's.
pub fn from_cli(s: &Store, post: &str, by: &str, b: &Value) -> Result<Value> {
    let list = b["findings"]
        .as_array()
        .context("invalid: findings is a list")?;
    anyhow::ensure!(
        list.len() as i64 <= MAX_FINDINGS,
        "invalid: at most {MAX_FINDINGS} findings"
    );
    let text = |v: &Value, n: usize| -> Option<String> {
        v.as_str()
            .map(|t| t.chars().take(n).collect::<String>())
            .filter(|t| !t.trim().is_empty())
    };
    let now = now_ms();
    s.conn().execute(
        "DELETE FROM srv_coderabbit_findings WHERE post = ?1 AND id LIKE 'cli:%'",
        [post],
    )?;
    for (i, f) in list.iter().enumerate() {
        let body = text(&f["comment"], 60_000)
            .or_else(|| text(&f["codegenInstructions"], 60_000))
            .unwrap_or_default();
        let title = text(&f["title"], 200)
            .or_else(|| body.lines().next().map(|l| l.chars().take(200).collect()))
            .unwrap_or_else(|| "Finding".into());
        let suggestion = match &f["suggestions"] {
            Value::Array(a) => {
                let t: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                (!t.is_empty()).then(|| t.join("\n\n").chars().take(20_000).collect())
            }
            v => text(v, 20_000),
        };
        s.conn().execute(
            "INSERT INTO srv_coderabbit_findings(post, id, file, line, severity, title, body, suggestion, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                post,
                format!("cli:{}", i + 1),
                text(&f["fileName"], 1000).or_else(|| text(&f["file"], 1000)),
                f["startLine"].as_i64().or_else(|| f["line"].as_i64()),
                cli_severity(f["severity"].as_str().unwrap_or("")),
                title,
                body,
                suggestion,
                now
            ],
        )?;
    }
    let handle = s.person(by).map(|p| p.handle).unwrap_or_default();
    let summary = format!(
        "Reviewed with CodeRabbit's command-line tool by @{handle}: {} finding{}.",
        list.len(),
        if list.len() == 1 { "" } else { "s" }
    );
    set_state(s, post, "reviewed", Some(&summary))?;
    crate::db::audit(s, by, "coderabbit_cli", &format!("{post} {}", list.len()))?;
    report(s, post)
}

async fn post_findings(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space: String = s
                    .conn()
                    .query_row(
                        "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                        [&post],
                        |r| r.get(0),
                    )
                    .optional()?
                    .context("not found")?;
                let role = s.role(&space, &a.account)?.context("not found")?;
                anyhow::ensure!(
                    role != "guest",
                    "forbidden: guests don't send review findings"
                );
                from_cli(s, &post, &a.account, &b)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/forge/{post}/coderabbit", get(get_report))
        .route(
            "/v1/forge/{post}/coderabbit/findings",
            axum::routing::post(post_findings),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_coderabbit_markers() {
        assert!(is_coderabbit("coderabbitai[bot]"));
        assert!(is_coderabbit("CodeRabbitAI"));
        assert!(!is_coderabbit("rabbit"));
        let f = finding(
            "_⚠️ Potential issue_ | _🟠 Major_\n\n**Unchecked index can panic.**\n\nUse get().\n\n```suggestion\nlet x = v.get(i)?;\n```\n",
        );
        assert_eq!(f.severity, "major");
        assert_eq!(f.title, "Unchecked index can panic.");
        assert_eq!(f.suggestion.as_deref(), Some("let x = v.get(i)?;"));
        assert_eq!(finding("_🧹 Nitpick_\n\nTypo in comment.").severity, "nit");
        assert_eq!(
            finding("_🛠️ Refactor suggestion_\n\n**Split this.**").severity,
            "minor"
        );
        assert_eq!(
            finding("_🔴 Critical_ **SQL injection**").severity,
            "critical"
        );
        assert_eq!(finding("Looks fine.").title, "Looks fine.");
        assert_eq!(
            state_of("<!-- walkthrough_start -->\n## Walkthrough"),
            Some("reviewed")
        );
        assert_eq!(
            state_of("Currently processing new changes in this PR."),
            Some("reviewing")
        );
        assert_eq!(state_of("> [!NOTE]\n> Reviews paused"), Some("paused"));
        assert_eq!(state_of("Thanks!"), None);
    }

    #[test]
    fn keeps_state_and_findings_per_post() {
        let s = Store::memory().unwrap();
        s.conn().execute_batch(SCHEMA).unwrap();
        seen(&s, "p1", "someone", "## Walkthrough", None).unwrap();
        assert_eq!(brief(&s, "p1").unwrap(), Value::Null);
        seen(&s, "p1", "coderabbitai[bot]", "Review in progress", None).unwrap();
        assert_eq!(brief(&s, "p1").unwrap()["state"], "reviewing");
        let body = "_⚠️ Potential issue_\n\n**Off by one.**";
        seen(
            &s,
            "p1",
            "coderabbitai[bot]",
            body,
            Some(("c1", "src/a.rs", Some(12))),
        )
        .unwrap();
        seen(
            &s,
            "p1",
            "coderabbitai[bot]",
            body,
            Some(("c1", "src/a.rs", Some(12))),
        )
        .unwrap();
        seen(
            &s,
            "p1",
            "coderabbitai[bot]",
            "_🧹 Nitpick_ x",
            Some(("c2", "b.rs", None)),
        )
        .unwrap();
        seen(
            &s,
            "p1",
            "coderabbitai[bot]",
            "## Walkthrough\nIt adds things.",
            None,
        )
        .unwrap();
        let b = brief(&s, "p1").unwrap();
        assert_eq!(b["state"], "reviewed");
        assert_eq!(b["findings"], 2);
        assert_eq!(b["by_severity"]["major"], 1);
        let r = report(&s, "p1").unwrap();
        assert_eq!(r["findings"][0]["title"], "Off by one.");
        assert_eq!(r["findings"][0]["line"], 12);
        assert!(r["summary"].as_str().unwrap().contains("It adds things"));
    }
}
