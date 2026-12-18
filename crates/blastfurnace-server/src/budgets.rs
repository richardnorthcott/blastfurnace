// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Budgets (feature `budgets`): what a space may spend in a month,
//! quarter, year or in all, against what [spend](crate::spend) has
//! recorded for it, with a straight-line forecast to the period's end.
//!
//! Space admins (`manage.space`) set a space's budget; its members read
//! it. Spend is counted in the budget's currency only; other currencies
//! are listed beside it, not converted.

use anyhow::{bail, ensure, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use blastfurnace_proto::projects::{civil_from_days, days_from_civil};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_budgets(
    space TEXT PRIMARY KEY,
    amount_micros INTEGER NOT NULL,
    currency TEXT NOT NULL,
    period TEXT NOT NULL,
    set_by TEXT NOT NULL,
    set_at INTEGER NOT NULL
);
"#;

pub const PERIODS: &[&str] = &["month", "quarter", "year", "total"];

const DAY: i64 = 86_400_000;

/// The period (UTC) that holds `now`: [start, end). A `total` budget runs
/// from when it was set, with no end.
pub fn window(period: &str, now: i64, set_at: i64) -> (i64, Option<i64>) {
    let (y, m, _) = civil_from_days(now.div_euclid(DAY));
    let at = |y: i64, m: i64| {
        let months = y * 12 + (m - 1);
        days_from_civil(months.div_euclid(12), months.rem_euclid(12) + 1, 1) * DAY
    };
    match period {
        "month" => (at(y, m), Some(at(y, m + 1))),
        "quarter" => {
            let q = (m - 1) / 3 * 3 + 1;
            (at(y, q), Some(at(y, q + 3)))
        }
        "year" => (at(y, 1), Some(at(y + 1, 1))),
        _ => (set_at, None),
    }
}

/// Straight-line forecast: what's spent so far, scaled up by the share of
/// the period gone. With no end (or nothing gone yet), what's spent.
pub fn forecast(spent: f64, start: i64, end: Option<i64>, now: i64) -> f64 {
    match end {
        Some(end) if now > start && end > start => {
            let share = ((now - start) as f64 / (end - start) as f64).min(1.0);
            spent / share
        }
        _ => spent,
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Sets (or, with no amount, removes) a space's budget.
pub fn set(
    s: &Store,
    actor: &str,
    space: &str,
    amount: Option<f64>,
    currency: &str,
    period: &str,
) -> Result<()> {
    ensure!(
        crate::perms::can(s, actor, space, "manage.space")?,
        "forbidden: only space admins set its budget"
    );
    let Some(amount) = amount else {
        s.conn()
            .execute("DELETE FROM srv_budgets WHERE space = ?1", [space])?;
        crate::db::audit(s, actor, "budget_removed", space)?;
        return Ok(());
    };
    ensure!(
        amount.is_finite() && amount > 0.0 && amount <= 1e12,
        "invalid: a budget is a positive amount"
    );
    let cur = currency.trim().to_ascii_uppercase();
    ensure!(
        cur.len() == 3 && cur.bytes().all(|b| b.is_ascii_uppercase()),
        "invalid: currency is a three-letter code such as USD"
    );
    if !PERIODS.contains(&period) {
        bail!("invalid: period is month, quarter, year or total");
    }
    s.conn().execute(
        "INSERT INTO srv_budgets(space, amount_micros, currency, period, set_by, set_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(space) DO UPDATE SET amount_micros = excluded.amount_micros,
           currency = excluded.currency, period = excluded.period, set_by = excluded.set_by,
           set_at = CASE WHEN srv_budgets.period = excluded.period THEN srv_budgets.set_at ELSE excluded.set_at END",
        params![space, (amount * 1e6).round() as i64, cur, period, actor, now_ms()],
    )?;
    crate::db::audit(s, actor, "budget_set", space)?;
    Ok(())
}

/// A space's budget against its spend, for its members.
pub fn get(s: &Store, viewer: &str, space: &str, now: i64) -> Result<Value> {
    ensure!(s.role(space, viewer)?.is_some(), "not found: no such space");
    let row: Option<(i64, String, String, String, i64)> = s
        .conn()
        .query_row(
            "SELECT amount_micros, currency, period, set_by, set_at FROM srv_budgets WHERE space = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((micros, currency, period, set_by, set_at)) = row else {
        return Ok(json!({ "space": space, "amount": null }));
    };
    let (start, end) = window(&period, now, set_at);
    let mut by_cur: BTreeMap<String, f64> = BTreeMap::new();
    let mut q = s.conn().prepare(
        "SELECT currency, sum(amount_micros) FROM srv_spend
         WHERE space = ?1 AND at >= ?2 AND at <= ?3 GROUP BY currency",
    )?;
    for r in q.query_map(params![space, start, now], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })? {
        let (c, m) = r?;
        by_cur.insert(c, m as f64 / 1e6);
    }
    let spent = by_cur.remove(&currency).unwrap_or(0.0);
    let amount = micros as f64 / 1e6;
    let fc = forecast(spent, start, end, now);
    Ok(json!({
        "space": space,
        "amount": amount,
        "currency": currency,
        "period": period,
        "period_start": start,
        "period_end": end,
        "spent": round2(spent),
        "forecast": round2(fc),
        "remaining": round2(amount - spent),
        "over": spent > amount,
        "forecast_over": fc > amount,
        "other_currencies": by_cur,
        "set_by": set_by,
        "set_at": set_at,
    }))
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult, Shared};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/budget", axum::routing::get(get_budget).put(put_budget))
}

#[derive(Deserialize)]
struct SpaceQ {
    space: String,
}

async fn get_budget(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| get(s, &a.account, &q.space, now_ms()))).await?,
    ))
}

#[derive(Deserialize)]
struct SetReq {
    space: String,
    amount: Option<f64>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    period: Option<String>,
}

async fn put_budget(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SetReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = b.space.clone();
    let out = blocking(move || {
        srv.with_store(|s| {
            set(
                s,
                &a.account,
                &b.space,
                b.amount,
                b.currency.as_deref().unwrap_or("USD"),
                b.period.as_deref().unwrap_or("month"),
            )?;
            get(s, &a.account, &space, now_ms())
        })
    })
    .await?;
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i64, m: i64, d: i64) -> i64 {
        days_from_civil(y, m, d) * DAY
    }

    #[test]
    fn periods_and_forecasts() {
        let now = day(2027, 2, 15) + 12 * 3_600_000;
        assert_eq!(
            window("month", now, 0),
            (day(2027, 2, 1), Some(day(2027, 3, 1)))
        );
        assert_eq!(
            window("quarter", now, 0),
            (day(2027, 1, 1), Some(day(2027, 4, 1)))
        );
        assert_eq!(
            window("year", now, 0),
            (day(2027, 1, 1), Some(day(2028, 1, 1)))
        );
        assert_eq!(
            window("month", day(2026, 12, 31), 0),
            (day(2026, 12, 1), Some(day(2027, 1, 1)))
        );
        assert_eq!(window("total", now, 42), (42, None));
        // A quarter of the way through, 250 spent: 1000 by the end.
        let (s, e) = (day(2027, 1, 1), day(2027, 1, 5));
        assert_eq!(forecast(250.0, s, Some(e), day(2027, 1, 2)), 1000.0);
        assert_eq!(forecast(250.0, s, Some(e), s), 250.0);
        assert_eq!(forecast(250.0, s, Some(e), day(2027, 2, 1)), 250.0);
        assert_eq!(forecast(250.0, s, None, day(2027, 1, 2)), 250.0);
    }
}
