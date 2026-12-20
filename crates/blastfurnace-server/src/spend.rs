// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Spend: what AI and SaaS cost, per person, space (team or project) and
//! vendor.
//!
//! Three sources feed it:
//! - the server's own AI calls, recorded with their token counts and priced
//!   from the price table (Anthropic's list prices are built in; Master
//!   Smiths can change them or add any model);
//! - usage reported by nodes and agents (`spend_add` with tokens or an
//!   amount), so runs on people's machines count too;
//! - imports: invoices and seats from a CSV or from KeyRotate and
//!   FrontierStack, which know which services and keys exist and who holds
//!   them, but not what they cost. Their rows arrive with a vendor and
//!   person and, where the operator supplies it, an amount.
//!
//! Amounts are kept in millionths of the currency unit.

use crate::db;
use anyhow::{ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_spend(
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    account TEXT,
    space TEXT,
    vendor TEXT NOT NULL,
    item TEXT NOT NULL,
    kind TEXT NOT NULL,
    amount_micros INTEGER NOT NULL DEFAULT 0,
    currency TEXT NOT NULL DEFAULT 'USD',
    tokens_in INTEGER NOT NULL DEFAULT 0,
    tokens_out INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    added_by TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_spend_at ON srv_spend(at);
"#;

pub const KINDS: &[&str] = &["ai", "saas", "seat", "infra", "sandbox", "other"];

/// Price per million tokens, in millionths of the currency unit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Price {
    pub input: i64,
    pub output: i64,
    #[serde(default = "usd")]
    pub currency: String,
}

fn usd() -> String {
    "USD".into()
}

/// Anthropic list prices (first-party API, per million tokens).
fn builtin() -> BTreeMap<String, Price> {
    let p = |i: f64, o: f64| Price {
        input: (i * 1e6) as i64,
        output: (o * 1e6) as i64,
        currency: usd(),
    };
    BTreeMap::from([
        ("claude-fable-5-2".into(), p(8.0, 40.0)),
        ("claude-opus-5-5".into(), p(4.0, 20.0)),
        ("claude-sonnet-5-5".into(), p(2.0, 10.0)),
        ("claude-haiku-5-5".into(), p(0.10, 0.50)),
    ])
}

pub fn prices(s: &Store) -> Result<BTreeMap<String, Price>> {
    let mut p = builtin();
    if let Some(j) = s.meta_get("spend_prices")? {
        let mine: BTreeMap<String, Price> = serde_json::from_str(&j)?;
        p.extend(mine);
    }
    Ok(p)
}

pub fn set_price(s: &Store, actor: &str, model: &str, price: Option<Price>) -> Result<()> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: Master Smiths set prices"
    );
    let mut mine: BTreeMap<String, Price> = s
        .meta_get("spend_prices")?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    match price {
        Some(p) => {
            ensure!(p.input >= 0 && p.output >= 0, "prices can't be negative");
            mine.insert(model.to_string(), p);
        }
        None => {
            mine.remove(model);
        }
    }
    s.meta_set("spend_prices", &serde_json::to_string(&mine)?)?;
    db::audit(s, actor, "spend_price", model)?;
    Ok(())
}

/// The cost of a model call, if its price is known.
pub fn cost(
    s: &Store,
    model: &str,
    tokens_in: i64,
    tokens_out: i64,
) -> Result<Option<(i64, String)>> {
    let p = prices(s)?;
    Ok(p.get(model).map(|p| {
        (
            (tokens_in * p.input + tokens_out * p.output) / 1_000_000,
            p.currency.clone(),
        )
    }))
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub at: Option<i64>,
    /// A handle or account id; empty for shared costs.
    #[serde(default)]
    pub person: String,
    #[serde(default)]
    pub space: String,
    pub vendor: String,
    #[serde(default)]
    pub item: String,
    #[serde(default)]
    pub kind: String,
    /// In the currency's units, e.g. 12.50.
    #[serde(default)]
    pub amount: Option<f64>,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub tokens_in: i64,
    #[serde(default)]
    pub tokens_out: i64,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub source: String,
}

/// Records one line. People can record their own usage; Master Smiths and
/// space admins can record anyone's in their reach.
pub fn add(s: &Store, actor: &str, e: &Entry) -> Result<String> {
    ensure!(
        !e.vendor.trim().is_empty() && e.vendor.len() <= 80,
        "say which vendor"
    );
    let account = if e.person.trim().is_empty() {
        None
    } else if e.person.starts_with("a_") {
        Some(e.person.clone())
    } else {
        Some(
            s.account_by_handle(e.person.trim_start_matches('@'))?
                .context("no such person")?
                .id,
        )
    };
    let space = if e.space.is_empty() {
        None
    } else {
        Some(e.space.clone())
    };
    let admin = db::is_admin(s, actor)?;
    let space_admin = match &space {
        Some(sp) => matches!(s.role(sp, actor)?.as_deref(), Some("owner" | "admin")),
        None => false,
    };
    if !admin {
        if let Some(sp) = &space {
            ensure!(s.role(sp, actor)?.is_some(), "forbidden: not in that space");
        }
        ensure!(
            account.as_deref() == Some(actor) || space_admin,
            "forbidden: record your own spend, or ask a space admin"
        );
    }
    let kind = if e.kind.is_empty() {
        if e.tokens_in + e.tokens_out > 0 {
            "ai"
        } else {
            "saas"
        }
    } else {
        e.kind.as_str()
    };
    ensure!(KINDS.contains(&kind), "kind is one of {}", KINDS.join(", "));
    let item = if e.item.is_empty() {
        e.vendor.clone()
    } else {
        e.item.clone()
    };
    let (amount, currency) = match e.amount {
        Some(a) => {
            ensure!(
                a.is_finite() && a.abs() < 1e9,
                "that amount doesn't look right"
            );
            (
                (a * 1e6).round() as i64,
                if e.currency.is_empty() {
                    "USD".to_string()
                } else {
                    e.currency.to_uppercase()
                },
            )
        }
        None => cost(s, &item, e.tokens_in, e.tokens_out)?.unwrap_or((0, "USD".into())),
    };
    let id = new_id("sp");
    let source = if e.source.is_empty() {
        "manual"
    } else {
        e.source.as_str()
    };
    s.conn().execute(
        "INSERT INTO srv_spend(id, at, account, space, vendor, item, kind, amount_micros, currency, tokens_in, tokens_out, source, note, added_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![id, e.at.unwrap_or_else(now_ms), account, space, e.vendor.trim(), item, kind, amount, currency, e.tokens_in.max(0), e.tokens_out.max(0), source, e.note, actor],
    )?;
    Ok(id)
}

/// The server's own AI calls.
pub fn record_ai(
    s: &Store,
    account: &str,
    space: &str,
    vendor: &str,
    model: &str,
    tokens_in: i64,
    tokens_out: i64,
) -> Result<()> {
    let e = Entry {
        person: account.into(),
        space: space.into(),
        vendor: vendor.into(),
        item: model.into(),
        kind: "ai".into(),
        tokens_in,
        tokens_out,
        source: "server_ai".into(),
        ..Default::default()
    };
    // Recorded on the server's behalf, so no permission check.
    let (amount, currency) = cost(s, model, tokens_in, tokens_out)?.unwrap_or((0, "USD".into()));
    s.conn().execute(
        "INSERT INTO srv_spend(id, at, account, space, vendor, item, kind, amount_micros, currency, tokens_in, tokens_out, source, note, added_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'ai', ?7, ?8, ?9, ?10, 'server_ai', '', 'server')",
        params![new_id("sp"), now_ms(), e.person, e.space, e.vendor, e.item, amount, currency, tokens_in, tokens_out],
    )?;
    Ok(())
}

/// Imports CSV: date,person,space,vendor,item,kind,amount,currency,note
/// (a header row is skipped; dates are YYYY-MM-DD).
pub fn import_csv(s: &Store, actor: &str, csv: &str, source: &str) -> Result<Value> {
    let (mut ok, mut errors) = (0, vec![]);
    for (n, line) in csv.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || (n == 0 && line.to_lowercase().starts_with("date")) {
            continue;
        }
        let f: Vec<String> = split_csv(line);
        let get = |i: usize| f.get(i).cloned().unwrap_or_default();
        let at = parse_day(&get(0));
        let e = Entry {
            at,
            person: get(1),
            space: get(2),
            vendor: get(3),
            item: get(4),
            kind: get(5),
            amount: get(6).replace(',', "").parse().ok(),
            currency: get(7),
            note: get(8),
            source: source.into(),
            ..Default::default()
        };
        match add(s, actor, &e) {
            Ok(_) => ok += 1,
            Err(x) => errors.push(format!("line {}: {x}", n + 1)),
        }
    }
    db::audit(
        s,
        actor,
        "spend_import",
        &format!("{ok} lines from {source}"),
    )?;
    Ok(json!({ "imported": ok, "errors": errors }))
}

fn split_csv(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut q) = (vec![], String::new(), false);
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if q && it.peek() == Some(&'"') => {
                cur.push('"');
                it.next();
            }
            '"' => q = !q,
            ',' if !q => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

/// Midnight UTC of a YYYY-MM-DD day, in ms.
fn parse_day(d: &str) -> Option<i64> {
    let mut p = d.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, dd) = (p.next()??, p.next()??, p.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&dd) {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

/// Totals grouped by person, space, vendor, kind or month, for what the
/// viewer may see: Master Smiths see everything; space admins their spaces;
/// everyone their own.
pub fn report(s: &Store, viewer: &str, by: &str, from: i64, to: i64) -> Result<Value> {
    let key = match by {
        "person" => "coalesce(a.handle, '(shared)')",
        "space" => "coalesce(sp.name, '(no space)')",
        "vendor" => "e.vendor",
        "kind" => "e.kind",
        "item" => "e.vendor || ' · ' || e.item",
        "month" => "strftime('%Y-%m', e.at / 1000, 'unixepoch')",
        _ => anyhow::bail!("group by person, space, vendor, kind, item or month"),
    };
    let admin = db::is_admin(s, viewer)?;
    let scope = if admin {
        "?3 = ?3"
    } else {
        "(e.account = ?3 OR e.space IN (SELECT space FROM members WHERE account = ?3 AND role IN ('owner', 'admin')))"
    };
    let sql = format!(
        "SELECT {key}, e.currency, sum(e.amount_micros), sum(e.tokens_in), sum(e.tokens_out), count(*),
                sum(CASE WHEN e.kind = 'ai' AND e.amount_micros = 0 AND e.tokens_in + e.tokens_out > 0 THEN 1 ELSE 0 END)
         FROM srv_spend e
         LEFT JOIN accounts a ON a.id = e.account
         LEFT JOIN spaces sp ON sp.id = e.space
         WHERE e.at >= ?1 AND e.at < ?2 AND {scope}
         GROUP BY 1, 2 ORDER BY 3 DESC"
    );
    let mut q = s.conn().prepare(&sql)?;
    let rows: Vec<Value> = q
        .query_map(params![from, to, viewer], |r| {
            Ok(json!({
                "key": r.get::<_, String>(0)?, "currency": r.get::<_, String>(1)?,
                "amount": r.get::<_, i64>(2)? as f64 / 1e6, "tokens_in": r.get::<_, i64>(3)?, "tokens_out": r.get::<_, i64>(4)?,
                "lines": r.get::<_, i64>(5)?, "unpriced": r.get::<_, i64>(6)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    for r in &rows {
        *totals
            .entry(r["currency"].as_str().unwrap_or("USD").to_string())
            .or_default() += r["amount"].as_f64().unwrap_or(0.0);
    }
    let unpriced: i64 = rows
        .iter()
        .map(|r| r["unpriced"].as_i64().unwrap_or(0))
        .sum();
    let mut gaps = vec![
        "KeyRotate and FrontierStack say which services and keys exist and who holds them, not what they cost: import invoices or seat prices to fill that in.".to_string(),
        "AI used on people's own machines counts only when their node or agent reports it (blastfurnace worker does).".to_string(),
    ];
    if unpriced > 0 {
        gaps.insert(0, format!("{unpriced} AI lines have token counts but no price for their model; add one with spend_price."));
    }
    Ok(
        json!({ "by": by, "from": from, "to": to, "rows": rows, "totals": totals, "scope": if admin { "everyone" } else { "you and the spaces you run" }, "gaps": gaps }),
    )
}

/// The latest lines the viewer may see, for checking.
pub fn lines(s: &Store, viewer: &str, limit: i64) -> Result<Value> {
    let admin = db::is_admin(s, viewer)?;
    let mut q = s.conn().prepare(&format!(
        "SELECT e.id, e.at, a.handle, sp.name, e.vendor, e.item, e.kind, e.amount_micros, e.currency, e.tokens_in, e.tokens_out, e.source, e.note, e.run, e.estimated
         FROM srv_spend e LEFT JOIN accounts a ON a.id = e.account LEFT JOIN spaces sp ON sp.id = e.space
         WHERE {} ORDER BY e.at DESC LIMIT ?2",
        if admin { "?1 = ?1" } else { "(e.account = ?1 OR e.space IN (SELECT space FROM members WHERE account = ?1 AND role IN ('owner', 'admin')))" }
    ))?;
    let v: Vec<Value> = q
        .query_map(params![viewer, limit.clamp(1, 1000)], |r| {
            Ok(json!({ "id": r.get::<_, String>(0)?, "at": r.get::<_, i64>(1)?, "person": r.get::<_, Option<String>>(2)?, "space": r.get::<_, Option<String>>(3)?,
                "vendor": r.get::<_, String>(4)?, "item": r.get::<_, String>(5)?, "kind": r.get::<_, String>(6)?, "amount": r.get::<_, i64>(7)? as f64 / 1e6,
                "currency": r.get::<_, String>(8)?, "tokens_in": r.get::<_, i64>(9)?, "tokens_out": r.get::<_, i64>(10)?, "source": r.get::<_, String>(11)?, "note": r.get::<_, String>(12)?,
                "run": r.get::<_, Option<String>>(13)?, "estimated": r.get::<_, Option<bool>>(14)?.unwrap_or(false) }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let by: Option<String> = s
        .conn()
        .query_row("SELECT added_by FROM srv_spend WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    let by = by.context("not found")?;
    ensure!(
        by == actor || db::is_admin(s, actor)?,
        "forbidden: only who added it, or a Master Smith"
    );
    s.conn()
        .execute("DELETE FROM srv_spend WHERE id = ?1", [id])?;
    db::audit(s, actor, "spend_removed", id)?;
    Ok(())
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult, Shared};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/spend", get(get_report).post(post_entries))
        .route("/v1/spend/lines", get(get_lines))
        .route("/v1/spend/import", axum::routing::post(post_import))
        .route("/v1/spend/prices", get(get_prices).put(put_price))
        .route("/v1/spend/line/{id}", delete(del_line))
}

#[derive(Deserialize)]
struct ReportQ {
    #[serde(default = "person")]
    by: String,
    from: Option<i64>,
    to: Option<i64>,
}

fn person() -> String {
    "person".into()
}

async fn get_report(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ReportQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let to = q.to.unwrap_or_else(|| now_ms() + 1);
    let from = q.from.unwrap_or(to - 30 * 86_400_000);
    Ok(Json(
        blocking(move || srv.with_store(|s| report(s, &a.account, &q.by, from, to))).await?,
    ))
}

#[derive(Deserialize)]
struct LinesQ {
    limit: Option<i64>,
}

async fn get_lines(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<LinesQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| lines(s, &a.account, q.limit.unwrap_or(200)))).await?,
    ))
}

#[derive(Deserialize)]
struct Entries {
    entries: Vec<Entry>,
}

async fn post_entries(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Entries>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let ids = blocking(move || {
        srv.with_store(|s| {
            ensure!(b.entries.len() <= 1000, "at most 1000 lines at once");
            b.entries
                .iter()
                .map(|e| add(s, &a.account, e))
                .collect::<Result<Vec<_>>>()
        })
    })
    .await?;
    Ok(Json(json!({ "added": ids })))
}

#[derive(Deserialize)]
struct ImportReq {
    csv: String,
    #[serde(default)]
    source: String,
}

async fn post_import(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ImportReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let src = if b.source.is_empty() {
        "import".to_string()
    } else {
        b.source
    };
    Ok(Json(
        blocking(move || srv.with_store(|s| import_csv(s, &a.account, &b.csv, &src))).await?,
    ))
}

async fn get_prices(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| Ok(json!(prices(s)?)))).await?,
    ))
}

#[derive(Deserialize)]
struct PriceReq {
    model: String,
    price: Option<Price>,
}

async fn put_price(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PriceReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| set_price(s, &a.account, &b.model, b.price))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn del_line(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| remove(s, &a.account, &id))).await?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_and_days() {
        assert_eq!(
            split_csv(r#"2026-12-01,ken,,"Figma, Inc.",Seats,seat,"1,200.00",USD"#)[3],
            "Figma, Inc."
        );
        assert_eq!(parse_day("1970-01-02"), Some(86_400_000));
        assert_eq!(parse_day("2026-13-01"), None);
        let p = builtin();
        assert_eq!(p["claude-opus-5-5"].input, 4_000_000);
    }
}
