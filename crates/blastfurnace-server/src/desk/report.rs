// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Counter's reports (feature `counter.reports`).
//!
//! For a period `[from, to)`: tickets opened and closed; the median time
//! to a first response (over tickets opened in the period) and to
//! resolution (over tickets closed in it), in wall-clock milliseconds; the
//! share of SLAs met, over tickets opened in the period whose SLA is
//! settled (met or breached); the same by priority, owner and tag; and the
//! Forecourt's suggestions with the most votes. Members of the desk's
//! space read the report; space admins can export its tickets as CSV.

use super::{can_admin, desk_of, member, sla, DeskConfig};
use crate::{auth, blocking, ApiError, ApiResult, Shared};
use anyhow::{Context, Result};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use blastfurnace_engine::Store;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const DAY: i64 = 86_400_000;

/// One ticket, as the report sees it.
#[derive(Debug, Clone)]
struct Row {
    number: i64,
    subject: String,
    kind: String,
    status: String,
    priority: String,
    owner: String,
    tags: Vec<String>,
    created: i64,
    first_reply: Option<i64>,
    resolved: Option<i64>,
    sla: &'static str,
}

fn rows(s: &Store, space: &str, cfg: &DeskConfig, now: i64) -> Result<Vec<Row>> {
    let ids: Vec<String> = {
        let mut q = s
            .conn()
            .prepare("SELECT id FROM srv_tickets WHERE space = ?1 ORDER BY number")?;
        let v = q
            .query_map([space], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        v
    };
    let mut out = vec![];
    for id in ids {
        let t = sla::times(s, &id)?;
        let (number, subject, kind, owner, tags): (i64, String, String, Option<String>, String) =
            s.conn().query_row(
                "SELECT t.number, t.subject, t.kind, coalesce(a.handle, t.assignee), m.tags
                 FROM srv_tickets t JOIN srv_ticket_meta m ON m.ticket = t.id
                 LEFT JOIN accounts a ON a.id = t.assignee WHERE t.id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        let sla = sla::compute(cfg, &t, now).state;
        out.push(Row {
            number,
            subject,
            kind,
            status: t.status.clone(),
            priority: t.priority.clone(),
            owner: owner.unwrap_or_default(),
            tags: serde_json::from_str(&tags).unwrap_or_default(),
            created: t.created,
            first_reply: t.first_reply,
            resolved: if matches!(t.status.as_str(), "solved" | "closed") {
                t.resolved
            } else {
                None
            },
            sla,
        });
    }
    Ok(out)
}

fn median(mut v: Vec<i64>) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2
    })
}

/// The numbers for some tickets.
fn stats(rows: &[&Row], from: i64, to: i64) -> Value {
    let opened: Vec<&&Row> = rows
        .iter()
        .filter(|r| (from..to).contains(&r.created))
        .collect();
    let closed: Vec<&&Row> = rows
        .iter()
        .filter(|r| r.resolved.is_some_and(|t| (from..to).contains(&t)))
        .collect();
    let first = median(
        opened
            .iter()
            .filter_map(|r| r.first_reply.map(|f| f - r.created))
            .collect(),
    );
    let resolution = median(
        closed
            .iter()
            .filter_map(|r| r.resolved.map(|t| t - r.created))
            .collect(),
    );
    let met = opened.iter().filter(|r| r.sla == "met").count();
    let breached = opened.iter().filter(|r| r.sla == "breached").count();
    let pct = (met + breached > 0)
        .then(|| ((met as f64) * 1000.0 / ((met + breached) as f64)).round() / 10.0);
    json!({
        "opened": opened.len(), "closed": closed.len(),
        "median_first_response_ms": first, "median_resolution_ms": resolution,
        "sla_met": met, "sla_breached": breached, "sla_met_percent": pct,
    })
}

/// The report's numbers for a desk, at `now`.
pub fn report_data(s: &Store, space: &str, from: i64, to: i64, now: i64) -> Result<Value> {
    let (slug, cfg) = desk_of(s, space)?.context("not found: this space isn't a Counter")?;
    let all = rows(s, space, &cfg, now)?;
    let refs: Vec<&Row> = all.iter().collect();
    let mut by: BTreeMap<&str, BTreeMap<String, Vec<&Row>>> = BTreeMap::new();
    for r in &all {
        by.entry("priority")
            .or_default()
            .entry(r.priority.clone())
            .or_default()
            .push(r);
        by.entry("owner")
            .or_default()
            .entry(if r.owner.is_empty() {
                "(nobody)".into()
            } else {
                r.owner.clone()
            })
            .or_default()
            .push(r);
        for t in &r.tags {
            by.entry("tag")
                .or_default()
                .entry(t.clone())
                .or_default()
                .push(r);
        }
    }
    let mut out = json!({
        "space": space, "slug": slug, "from": from, "to": to,
        "totals": stats(&refs, from, to),
    });
    for k in ["priority", "owner", "tag"] {
        let mut m = Map::new();
        for (name, rs) in by.remove(k).unwrap_or_default() {
            let st = stats(&rs, from, to);
            if st["opened"] != 0 || st["closed"] != 0 {
                m.insert(name, st);
            }
        }
        out[format!("by_{k}")] = Value::Object(m);
    }
    let mut q = s.conn().prepare(
        "SELECT t.number, t.subject, t.status, (SELECT count(*) FROM srv_forum_votes v WHERE v.ticket = t.id) AS votes
         FROM srv_tickets t WHERE t.space = ?1 AND t.public = 1 AND t.kind = 'suggestion'
         ORDER BY votes DESC, t.number LIMIT 10",
    )?;
    let top: Vec<Value> = q
        .query_map(params![space], |r| {
            Ok(
                json!({ "number": r.get::<_, i64>(0)?, "subject": r.get::<_, String>(1)?,
                       "status": r.get::<_, String>(2)?, "votes": r.get::<_, i64>(3)? }),
            )
        })?
        .collect::<Result<_, _>>()?;
    out["top_suggestions"] = json!(top);
    Ok(out)
}

/// The report, for members of the desk's space.
pub fn report(s: &Store, account: &str, space: &str, from: i64, to: i64) -> Result<Value> {
    member(s, space, account)?;
    report_data(s, space, from, to, sla::now(s))
}

fn iso(t: Option<i64>) -> String {
    t.and_then(chrono::DateTime::from_timestamp_millis)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// One CSV cell: quoted, and never a formula when opened in a spreadsheet.
fn cell(v: &str) -> String {
    let v = if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{v}")
    } else {
        v.to_string()
    };
    format!("\"{}\"", v.replace('"', "\"\""))
}

/// The tickets opened in a period as CSV, for space admins. No customer
/// addresses or names.
pub fn csv(s: &Store, account: &str, space: &str, from: i64, to: i64) -> Result<String> {
    anyhow::ensure!(
        can_admin(s, space, account)?,
        "forbidden: space admins export the Counter's tickets"
    );
    let (_, cfg) = desk_of(s, space)?.context("not found: this space isn't a Counter")?;
    let mut out = String::from(
        "number,opened_at,closed_at,kind,status,priority,owner,tags,first_response_minutes,resolution_minutes,sla,subject\r\n",
    );
    for r in rows(s, space, &cfg, sla::now(s))? {
        if !(from..to).contains(&r.created) {
            continue;
        }
        let mins = |x: Option<i64>| x.map(|v| (v / 60_000).to_string()).unwrap_or_default();
        let line = [
            r.number.to_string(),
            iso(Some(r.created)),
            iso(r.resolved),
            r.kind.clone(),
            r.status.clone(),
            r.priority.clone(),
            r.owner.clone(),
            r.tags.join(" "),
            mins(r.first_reply.map(|f| f - r.created)),
            mins(r.resolved.map(|t| t - r.created)),
            r.sla.to_string(),
            r.subject.clone(),
        ]
        .iter()
        .map(|c| cell(c))
        .collect::<Vec<_>>()
        .join(",");
        out.push_str(&line);
        out.push_str("\r\n");
    }
    crate::db::audit(s, account, "counter_export", space)?;
    Ok(out)
}

// MARK: HTTP

#[derive(Deserialize)]
pub struct ReportQ {
    space: String,
    /// Milliseconds since 1970, or a date (`2026-12-01`, UTC).
    from: Option<String>,
    to: Option<String>,
}

/// A time from a query: milliseconds, or a UTC date.
pub fn when(v: &str) -> Result<i64> {
    let v = v.trim();
    if let Ok(n) = v.parse::<i64>() {
        return Ok(n);
    }
    let d = chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d")
        .context("invalid: from and to are milliseconds or dates such as 2026-12-01")?;
    Ok(d.and_hms_opt(0, 0, 0)
        .context("invalid date")?
        .and_utc()
        .timestamp_millis())
}

fn period(s: &Store, q: &ReportQ) -> Result<(i64, i64)> {
    let to = match &q.to {
        Some(t) => when(t)?,
        None => sla::now(s) + 1,
    };
    let from = match &q.from {
        Some(f) => when(f)?,
        None => to - 30 * DAY,
    };
    anyhow::ensure!(from < to, "invalid: from is before to");
    Ok((from, to))
}

pub async fn get_report(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ReportQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let (from, to) = period(s, &q)?;
                report(s, &a.account, &q.space, from, to)
            })
        })
        .await?,
    ))
}

pub async fn get_csv(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ReportQ>,
) -> Result<Response, ApiError> {
    let a = auth(&srv, &h).await?;
    let body = blocking(move || {
        srv.with_store(|s| {
            let (from, to) = period(s, &q)?;
            csv(s, &a.account, &q.space, from, to)
        })
    })
    .await?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"counter-report.csv\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medians_and_cells() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![5, 1, 3]), Some(3));
        assert_eq!(median(vec![4, 1, 3, 2]), Some(2));
        assert_eq!(cell("=SUM(A1)"), "\"'=SUM(A1)\"");
        assert_eq!(cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(when("2026-12-01").unwrap(), 1_796_083_200_000);
    }
}
