// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! An account limited to areas (feature `access.areas`), as its own app
//! follows it: what it may use, and deleting what this device kept from the
//! spaces it no longer has. The server enforces the limit.

use crate::{Client, Session};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

/// Meta key: the access the server last said, for the account in it.
pub(crate) const KEY: &str = "access";
const T: Duration = Duration::from_secs(30);

impl Client {
    fn access(&self, sess: &Session) -> Result<Value> {
        Ok(self
            .with_store(|s| s.meta_get(KEY))?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .filter(|v| v["account"] == sess.account)
            .unwrap_or(Value::Null))
    }

    /// Which limit this device knows; 0: none.
    pub(crate) fn access_rev(&self, sess: &Session) -> Result<i64> {
        Ok(self.access(sess)?["rev"].as_i64().unwrap_or(0))
    }

    /// The areas the signed-in account is limited to; null: no limit.
    pub(crate) fn areas(&self) -> Result<Value> {
        match self.session()? {
            Some(sess) => Ok(self.access(&sess)?["areas"].clone()),
            None => Ok(Value::Null),
        }
    }

    /// Keeps what `/v1/events` said of the account's access; whether it
    /// changed. With a new limit, whatever is here of a space that isn't on
    /// the server's list goes, also one whose removal never arrived.
    pub(crate) fn keep_access(&self, sess: &Session, v: &Value) -> Result<bool> {
        // A server without the feature says nothing.
        let Some(rev) = v["rev"].as_i64() else {
            return Ok(false);
        };
        if rev == self.access_rev(sess)? {
            return Ok(false);
        }
        if let Some(keep) = v["spaces"].as_array() {
            let gone: Vec<String> = self.with_store(|s| {
                // One made here that the server hasn't heard of yet has no
                // events, and stays.
                let here: Vec<String> = s
                    .conn()
                    .prepare("SELECT space FROM events UNION SELECT space FROM kept")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(here
                    .into_iter()
                    .filter(|h| !keep.iter().any(|k| k == h))
                    .collect())
            })?;
            for space in gone {
                self.with_store(|s| {
                    s.forget_space(&space)?;
                    s.meta_set(&format!("left:{space}"), "1")
                })?;
                self.forget_kept_of(&space)?;
                let _ = self.e2ee_forget(&space);
            }
        }
        if !v["areas"].is_null() {
            crate::jobs::forget(self)?;
        }
        // Last: stopped before here, the next sync does it again.
        let kept = json!({"account": sess.account, "rev": rev, "areas": v["areas"]});
        self.with_store(|s| s.meta_set(KEY, &kept.to_string()))?;
        Ok(true)
    }
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "access" => c.get(&sess, "/v1/admin/access", T),
        "access_members" => {
            let mut q = vec![];
            for k in ["q", "id", "after"] {
                if let Some(v) = r[k].as_str() {
                    q.push(format!("{k}={}", crate::actions::pct_pub(v)));
                }
            }
            if let Some(n) = r["limit"].as_i64() {
                q.push(format!("limit={n}"));
            }
            c.get(&sess, &format!("/v1/admin/members?{}", q.join("&")), T)
        }
        _ => {
            let id = r["account"].as_str().context("account is required")?;
            let areas = r
                .get("areas")
                .context("areas is required; null gives full access")?;
            let v = c.send_or(
                c.http
                    .put(c.url(
                        &sess.server,
                        &format!("/v1/admin/members/{}/access", crate::actions::pct_pub(id)),
                    ))
                    .bearer_auth(&sess.token)
                    .json(&json!({"areas": areas, "leave": r["leave"] == true}))
                    .timeout(T),
                Some("in_other_spaces"),
            );
            c.on_signed_out(&sess.token, v)
        }
    }
}
