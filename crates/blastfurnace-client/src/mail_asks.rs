// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Asking a person's own mail app for an email (feature `mail.asks`): a
//! draft, a send or a send at a set time, from a post. The person decides in
//! the mail app; the server only passes the request on and keeps its state.

use crate::actions::{os, pct_pub};
use crate::Client;
use anyhow::{bail, ensure, Result};
use blastfurnace_proto::new_id;
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(30);

/// `to`, `cc` or `bcc`: a list, or one string with commas between.
fn addresses(v: &Value) -> Result<Vec<String>> {
    Ok(match v {
        Value::Null => vec![],
        Value::String(t) => split(t),
        Value::Array(a) if a.iter().all(Value::is_string) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        _ => bail!("invalid: to, cc and bcc are lists of email addresses"),
    })
}

/// At commas and semicolons, but not those in a quoted name.
fn split(t: &str) -> Vec<String> {
    let (mut out, mut one, mut quoted) = (vec![], String::new(), false);
    for ch in t.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                one.push(ch);
            }
            ',' | ';' | '\n' if !quoted => out.push(std::mem::take(&mut one)),
            _ => one.push(ch),
        }
    }
    out.push(one);
    out.iter()
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "mail_ask" => {
            let mut b = json!({
                // Made here, so sending it again after a lost answer asks once.
                "id": os(r, "id").unwrap_or_else(|| new_id("ma")),
                "post": crate::actions::s(r, "post")?,
                "to": addresses(&r["to"])?, "cc": addresses(&r["cc"])?, "bcc": addresses(&r["bcc"])?,
                "subject": os(r, "subject").unwrap_or_default(),
                "body": os(r, "body").unwrap_or_default(),
                "send": r["send"].as_bool().unwrap_or(false) || !r["send_at"].is_null(),
                "comment": r["comment"].as_bool().unwrap_or(false),
                "by_agent": r["agent"].as_bool().unwrap_or(false),
            });
            if !r["send_at"].is_null() {
                ensure!(
                    r["send_at"].is_i64(),
                    "invalid: send_at is a time in ms since 1970"
                );
                b["send_at"] = r["send_at"].clone();
            }
            if let Some(m) = os(r, "in_reply_to") {
                b["in_reply_to"] = json!(m);
            }
            let run = os(r, "run").or_else(|| {
                std::env::var("BLASTFURNACE_RUN")
                    .ok()
                    .filter(|x| !x.is_empty())
            });
            if let Some(run) = run {
                b["run"] = json!(run);
            }
            if let Some(clean) = crate::secrets::scrubbed(c, &b) {
                b = clean;
            }
            c.post(&sess, "/v1/mail/asks", &b)
        }
        "mail_asks" => {
            let mut q = vec![format!("open={}", r["open"].as_bool().unwrap_or(false))];
            for k in ["post", "space"] {
                if let Some(v) = os(r, k) {
                    q.push(format!("{k}={}", pct_pub(&v)));
                }
            }
            c.get(&sess, &format!("/v1/mail/asks?{}", q.join("&")), T)
        }
        "mail_ask_withdraw" => c.post(
            &sess,
            &format!(
                "/v1/mail/asks/{}/withdraw",
                pct_pub(crate::actions::s(r, "id")?)
            ),
            &json!({}),
        ),
        a => bail!("unknown action {a}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_lines_of_addresses() {
        assert_eq!(
            addresses(&json!("\"Ito, Ken\" <ken@example.com>, mia@example.com;")).unwrap(),
            ["\"Ito, Ken\" <ken@example.com>", "mia@example.com"]
        );
        assert_eq!(
            addresses(&json!([" a@example.com ", ""])).unwrap(),
            ["a@example.com"]
        );
        assert!(addresses(&Value::Null).unwrap().is_empty());
        assert!(addresses(&json!([1])).is_err());
    }
}
