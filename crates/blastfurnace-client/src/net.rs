// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Talking to the host: sign-in, sending the outbox, pulling the log.

use crate::e2ee::Opened;
use crate::newer::Took;
use crate::{client_capabilities, normalize_server, Client, Session};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::kept::{Kept, Reading, Why};
use blastfurnace_engine::LogEntry;
use blastfurnace_proto::capabilities::{negotiate, Capabilities};
use blastfurnace_proto::{AccountInfo, DeviceInfo, Op, Signed};
use rusqlite::params;
use serde_json::{json, Value};
use std::time::Duration;

/// A time limit for a request. The tests run client and server together,
/// often on a busy machine, so there it is ten times as long: slow isn't wrong.
pub(crate) fn patient(limit: Duration) -> Duration {
    if cfg!(test) {
        limit * 10
    } else {
        limit
    }
}

/// What the directory said about hidden accounts: `{accounts, named}`.
const HIDDEN_KEY: &str = "hidden_accounts";

impl Client {
    pub(crate) fn url(&self, server: &str, path: &str) -> String {
        format!("{}{path}", self.way(server))
    }

    pub(crate) fn send(&self, rb: reqwest::blocking::RequestBuilder) -> Result<Value> {
        self.send_or(rb, None)
    }

    /// [`Client::send`], where a refusal with the code `answer` is an
    /// answer too: its body says more than its words.
    pub(crate) fn send_or(
        &self,
        rb: reqwest::blocking::RequestBuilder,
        answer: Option<&str>,
    ) -> Result<Value> {
        let resp = rb.send().map_err(|e| {
            if e.is_timeout() || e.is_connect() {
                anyhow!(crate::reach::unreachable(
                    e.url().map_or("", |u| u.as_str())
                ))
            } else {
                anyhow!("offline: {e}")
            }
        })?;
        let status = resp.status();
        let body: Value = resp.json().unwrap_or_else(|_| json!({}));
        if status.is_success() || (answer.is_some() && body["code"].as_str() == answer) {
            return Ok(body);
        }
        let msg = body["error"]
            .as_str()
            .unwrap_or("the server refused")
            .to_string();
        // Refusals with a code the app acts on keep it at the front.
        for code in [
            "reauth_required",
            "mfa_setup_required",
            "mfa_required",
            "setup_required",
            "outside_areas",
            "app_too_old",
        ] {
            if body["code"] == code {
                let rest = msg
                    .trim_start_matches("forbidden: ")
                    .trim_start_matches(code);
                bail!("{code}: {}", rest.trim_start_matches(':').trim());
            }
        }
        match status.as_u16() {
            401 => {
                bail!("signed_out: {}", msg.trim_start_matches("unauthorized: "))
            }
            403 => bail!("forbidden: {}", msg.trim_start_matches("forbidden: ")),
            404 => bail!("not found: {msg}"),
            429 => bail!("{msg}"),
            _ => bail!("{msg}"),
        }
    }

    pub(crate) fn get(&self, sess: &Session, path: &str, timeout: Duration) -> Result<Value> {
        let r = self.send(
            self.http
                .get(self.url(&sess.server, path))
                .bearer_auth(&sess.token)
                .timeout(patient(timeout)),
        );
        self.on_signed_out(&sess.token, r)
    }

    /// A GET whose answer is text rather than JSON (a CSV export).
    pub(crate) fn get_text(&self, sess: &Session, path: &str, timeout: Duration) -> Result<String> {
        let resp = self
            .http
            .get(self.url(&sess.server, path))
            .bearer_auth(&sess.token)
            .timeout(patient(timeout))
            .send()
            .map_err(|e| {
                if e.is_timeout() || e.is_connect() {
                    anyhow!("offline: can't reach the server")
                } else {
                    anyhow!("offline: {e}")
                }
            })?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if status.is_success() {
            return Ok(text);
        }
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| format!("the server answered {status}"));
        match status.as_u16() {
            401 => bail!("signed_out: {}", msg.trim_start_matches("unauthorized: ")),
            403 => bail!("forbidden: {}", msg.trim_start_matches("forbidden: ")),
            404 => bail!("not found: {msg}"),
            _ => bail!("{msg}"),
        }
    }

    /// A POST that may take a while (an AI answer).
    pub(crate) fn post_long(
        &self,
        sess: &Session,
        path: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let r = self.send(
            self.http
                .post(self.url(&sess.server, path))
                .bearer_auth(&sess.token)
                .json(body)
                .timeout(patient(timeout)),
        );
        self.on_signed_out(&sess.token, r)
    }

    pub(crate) fn delete(&self, sess: &Session, path: &str) -> Result<Value> {
        let r = self.send(
            self.http
                .delete(self.url(&sess.server, path))
                .bearer_auth(&sess.token)
                .timeout(patient(Duration::from_secs(30))),
        );
        self.on_signed_out(&sess.token, r)
    }

    pub(crate) fn put(&self, sess: &Session, path: &str, body: &Value) -> Result<Value> {
        let r = self.send(
            self.http
                .put(self.url(&sess.server, path))
                .bearer_auth(&sess.token)
                .json(body)
                .timeout(patient(Duration::from_secs(30))),
        );
        self.on_signed_out(&sess.token, r)
    }

    /// Sends a file on this device to the Smelter, in pieces that fit under
    /// any upload limit the server may have.
    pub(crate) fn smelter_upload(&self, sess: &Session, local: &str) -> Result<Value> {
        use std::io::Read;
        const PIECE: usize = 900 * 1024;
        let mut f = std::fs::File::open(local).with_context(|| format!("not found: {local}"))?;
        let mut buf = vec![0u8; PIECE];
        let mut id: Option<String> = None;
        let mut sent: u64 = 0;
        let mut last = json!({});
        loop {
            let mut n = 0;
            while n < PIECE {
                let k = f.read(&mut buf[n..])?;
                if k == 0 {
                    break;
                }
                n += k;
            }
            if n == 0 && id.is_some() {
                break;
            }
            let path = match &id {
                None => "/v1/smelter/uploads".to_string(),
                Some(i) => format!("/v1/smelter/uploads/{i}?offset={sent}"),
            };
            let r = self.send(
                self.http
                    .post(self.url(&sess.server, &path))
                    .bearer_auth(&sess.token)
                    .header("content-type", "application/octet-stream")
                    .body(buf[..n].to_vec())
                    .timeout(patient(Duration::from_secs(120))),
            );
            last = self.on_signed_out(&sess.token, r)?;
            id = last["upload"].as_str().map(str::to_string);
            ensure!(id.is_some(), "the server didn't take the upload");
            sent += n as u64;
            if n < PIECE {
                break;
            }
        }
        Ok(last)
    }

    /// A request before signing in (no session), to a server this client
    /// has checked.
    pub(crate) fn post_anon(&self, server: &str, path: &str, body: &Value) -> Result<Value> {
        let server = normalize_server(server)?;
        self.check_server(&server)?;
        self.send(
            self.http
                .post(self.url(&server, path))
                .json(body)
                .timeout(patient(Duration::from_secs(30))),
        )
    }

    pub(crate) fn post(&self, sess: &Session, path: &str, body: &Value) -> Result<Value> {
        let r = self.send(
            self.http
                .post(self.url(&sess.server, path))
                .bearer_auth(&sess.token)
                .json(body)
                .timeout(patient(Duration::from_secs(30))),
        );
        self.on_signed_out(&sess.token, r)
    }

    /// One JSON-RPC message through the server's MCP proxy. Returns the
    /// answers (a JSON body, or the `data:` lines of an event stream) and
    /// the MCP session id the server gave.
    pub(crate) fn mcp_rpc(
        &self,
        sess: &Session,
        mcp: &str,
        run: Option<&str>,
        session: Option<&str>,
        body: &Value,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let mut path = format!("/v1/mcp/{mcp}/rpc");
        if let Some(r) = run {
            path.push_str(&format!("?run={r}"));
        }
        let mut rb = self
            .http
            .post(self.url(&sess.server, &path))
            .bearer_auth(&sess.token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .json(body)
            .timeout(patient(Duration::from_secs(120)));
        if let Some(s) = session {
            rb = rb.header("mcp-session-id", s);
        }
        let resp = rb
            .send()
            .map_err(|_| anyhow!("offline: can't reach the server"))?;
        let status = resp.status();
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.starts_with("text/event-stream"));
        let text = resp.text().unwrap_or_default();
        if !status.is_success() && status.as_u16() != 202 {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_string))
                .unwrap_or_else(|| format!("the MCP server answered {status}"));
            bail!("{msg}");
        }
        let msgs = if sse {
            text.lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .filter_map(|d| serde_json::from_str(d.trim()).ok())
                .collect()
        } else {
            serde_json::from_str::<Value>(&text)
                .ok()
                .into_iter()
                .collect()
        };
        Ok((msgs, sid))
    }

    /// When the server says the session ended, forget the token (keep the
    /// library and device key so signing in again picks up where it was).
    /// Forgets the session when the server says `token` is signed out, but
    /// only while it is still this device's session: a late answer to a
    /// request made before signing out and in again must not end the new one.
    pub(crate) fn on_signed_out(&self, token: &str, r: Result<Value>) -> Result<Value> {
        if let Err(e) = &r {
            if e.to_string().starts_with("signed_out:") {
                let _ = self.with_store(|s| forget_session_if(s, token));
            }
        }
        r
    }

    pub(crate) fn server_info(&self, server: &str) -> Result<Value> {
        let server = normalize_server(server)?;
        self.send(
            self.http
                .get(self.url(&server, "/.well-known/blastfurnace"))
                .timeout(patient(Duration::from_secs(15))),
        )
    }

    /// Fetch the server's capabilities, check we can still talk to it, and
    /// keep them (for `capabilities`, and to notice upgrades during sync).
    pub(crate) fn refresh_capabilities(&self, server: &str) -> Result<Value> {
        let info = self.server_info(server)?;
        let caps = Capabilities::from_json(&info)?;
        negotiate(&client_capabilities(), &caps)?;
        self.with_store(|s| {
            s.meta_set("server_capabilities", &info.to_string())?;
            s.meta_set("capabilities_digest", &caps.digest)
        })?;
        Ok(info)
    }

    /// What this client and its server can use together: refreshed from the
    /// server when it can be reached, otherwise as last seen.
    pub(crate) fn capabilities(&self) -> Result<Value> {
        let sess = self.require_session()?;
        let (info, fresh) = match self.refresh_capabilities(&sess.server) {
            Ok(v) => (v, true),
            Err(e) if e.to_string().starts_with("offline") => {
                let cached = self.with_store(|s| s.meta_get("server_capabilities"))?;
                let v: Value = cached
                    .and_then(|c| serde_json::from_str(&c).ok())
                    .ok_or(e)?;
                (v, false)
            }
            Err(e) => return Err(e),
        };
        let server = Capabilities::from_json(&info)?;
        let client = client_capabilities();
        let agreement = negotiate(&client, &server)?;
        Ok(json!({
            "server": info,
            "client": client,
            "agreement": agreement,
            "updates": crate::needs::updates(&info),
            "fresh": fresh,
        }))
    }

    /// Sign in (or create an account with `register`).
    pub(crate) fn sign_in(&self, server: &str, body: Value, register: bool) -> Result<Session> {
        Ok(self.sign_in_full(server, body, register)?.0)
    }

    /// Checks we can talk to a server, before sending it anything that
    /// matters.
    pub(crate) fn check_server(&self, server: &str) -> Result<(Value, Capabilities)> {
        let info = self.server_info(server)?;
        let caps = Capabilities::from_json(&info)?;
        negotiate(&client_capabilities(), &caps)?;
        Ok((info, caps))
    }

    /// [`Client::sign_in`], with the server's whole answer too.
    pub(crate) fn sign_in_full(
        &self,
        server: &str,
        body: Value,
        register: bool,
    ) -> Result<(Session, Value)> {
        let server = normalize_server(server)?;
        self.check_server(&server)?;
        let key = self.device_key()?;
        let mut body = body;
        body["device"] = json!({ "public": key.public().to_b64(), "name": device_name() });
        let path = if register {
            "/v1/register"
        } else {
            "/v1/login"
        };
        let r = self.send(
            self.http
                .post(self.url(&server, path))
                .json(&body)
                .timeout(patient(Duration::from_secs(30))),
        )?;
        let sess = self.keep_session(&server, &r)?;
        Ok((sess, r))
    }

    /// Keeps the session a server answered a sign-in (or a pairing) with,
    /// if it is for this device.
    pub(crate) fn keep_session(&self, server: &str, r: &Value) -> Result<Session> {
        let server = server.to_string();
        let (info, caps) = self.check_server(&server)?;
        let key = self.device_key()?;
        let account: AccountInfo = serde_json::from_value(r["account"].clone())?;
        let sess = Session {
            server: server.clone(),
            token: r["token"].as_str().context("no token")?.to_string(),
            account: account.id.clone(),
            handle: account.handle.clone(),
            name: account.name.clone(),
            device: r["device"].as_str().context("no device")?.to_string(),
            admin: r["admin"].as_bool().unwrap_or(false),
        };
        anyhow::ensure!(
            sess.device == key.public().id(),
            "the server registered a different device key"
        );
        self.with_store(|s| {
            // A different account or server means a different library.
            if let Some(old) = s.meta_get("session_account")? {
                if old != format!("{}|{}", sess.server, sess.account) {
                    bail!("this library belongs to another account; sign out and erase it first");
                }
            }
            s.meta_set(
                "session_account",
                &format!("{}|{}", sess.server, sess.account),
            )?;
            s.upsert_account(&account)?;
            // The answer names you by your own handle; to others a hidden
            // account has another one, which the directory gives.
            s.meta_delete("directory_version")?;
            s.meta_set("server_capabilities", &info.to_string())?;
            s.meta_set("capabilities_digest", &caps.digest)?;
            // An agent's session is rotated before it ends (`sync`).
            match r["session"]["rotate_after"].as_i64() {
                Some(t) => s.meta_set("session_rotate_after", &t.to_string())?,
                None => s.meta_delete("session_rotate_after")?,
            }
            s.meta_set("session", &serde_json::to_string(&sess)?)
        })?;
        Ok(sess)
    }

    /// Whether the directory names hidden accounts to you, and which they are.
    pub(crate) fn hidden_accounts(s: &blastfurnace_engine::Store) -> Result<(bool, Vec<String>)> {
        let v: Value = s
            .meta_get(HIDDEN_KEY)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(Value::Null);
        let ids = serde_json::from_value(v["accounts"].clone()).unwrap_or_default();
        Ok((v["named"] == true, ids))
    }

    pub(crate) fn refresh_directory(&self, sess: &Session) -> Result<()> {
        let d = self.get(sess, "/v1/directory", Duration::from_secs(30))?;
        let accounts: Vec<AccountInfo> = serde_json::from_value(d["accounts"].clone())?;
        let devices: Vec<DeviceInfo> = serde_json::from_value(d["devices"].clone())?;
        self.with_store(|s| {
            for a in &accounts {
                s.upsert_account(a)?;
            }
            // Admins who hid their account (accounts.hidden).
            match d.get("hidden") {
                Some(h) => s.meta_set(HIDDEN_KEY, &h.to_string())?,
                None => s.meta_delete(HIDDEN_KEY)?,
            }
            for dv in &devices {
                // A key the server moves to another account is refused by the store.
                if let Err(e) = s.upsert_device(dv) {
                    let n: i64 = s
                        .meta_get("security_warnings")?
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    s.meta_set("security_warnings", &(n + 1).to_string())?;
                    s.meta_set("last_security_warning", &format!("device {}: {e}", dv.id))?;
                }
            }
            // The server's own account, which may take a limited account out of
            // a space it isn't in itself (`access.areas`).
            if let Some(a) = s.account_by_handle("furnace")?.filter(|a| a.agent) {
                s.meta_set(blastfurnace_engine::INTEGRATION_KEY, &a.id)?;
            }
            // Which devices the server signs for (`via`), to mark what they wrote.
            s.set_device_via(d["devices"].as_array().map_or(&[][..], |v| v.as_slice()))?;
            Ok(())
        })?;
        // Device logs (devices.log): brought up to the server's heads
        // before the version is marked, so a failure is tried again.
        crate::keys::sync(self, sess, &d["logs"])?;
        self.with_store(|s| {
            s.meta_set(
                "directory_version",
                &d["version"].as_i64().unwrap_or(0).to_string(),
            )
        })
    }

    /// Send queued events. Returns how many the host accepted.
    pub(crate) fn push(&self, sess: &Session) -> Result<usize> {
        Ok(self.push_inner(sess)?.0)
    }

    /// [`Client::push`], also answering whether the host refused a sealed
    /// event as stale (sealed in an epoch it has moved past): it waits in
    /// the outbox and is sealed again after the next pull.
    pub(crate) fn push_inner(&self, sess: &Session) -> Result<(usize, bool)> {
        let mut sent = 0;
        let mut stale = false;
        type Row = (String, String, String, Option<String>);
        let rows: Vec<Row> = self.with_store(|s| {
            let mut st = s.conn().prepare(
                "SELECT id, space, json, sealed FROM outbox WHERE error IS NULL ORDER BY created_at, rowid",
            )?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })?;
        let mut reconciled = std::collections::BTreeSet::new();
        for chunk in rows.chunks(100) {
            let mut events: Vec<Signed> = vec![];
            // Sent event id -> outbox row.
            let mut rows_of = std::collections::HashMap::new();
            for (id, space, json, sealed) in chunk {
                let ev: Signed = serde_json::from_str(json)?;
                let out = if ev.event.e2ee.is_none()
                    && ev.event.op.sealable()
                    && self.seal_needed(space)?
                {
                    match sealed {
                        Some(j) => serde_json::from_str(j)?,
                        None => {
                            // Remove whoever must go before sealing anything.
                            if reconciled.insert(space.clone()) {
                                if let Err(e) = self.e2ee_reconcile(sess, space) {
                                    if e.to_string().starts_with("offline") {
                                        return Err(e);
                                    }
                                }
                            }
                            match self.e2ee_seal(&ev) {
                                Ok(s) => {
                                    self.with_store(|st| {
                                        st.conn().execute(
                                            "UPDATE outbox SET sealed = ?2 WHERE id = ?1",
                                            params![id, serde_json::to_string(&s)?],
                                        )?;
                                        Ok(())
                                    })?;
                                    s
                                }
                                // Not in the group yet: wait for a welcome.
                                Err(e) if e.to_string().starts_with("e2ee_wait") => continue,
                                Err(e) => {
                                    self.with_store(|st| {
                                        st.conn().execute(
                                            "UPDATE outbox SET error = ?2, attempts = attempts + 1 WHERE id = ?1",
                                            params![id, e.to_string()],
                                        )?;
                                        Ok(())
                                    })?;
                                    continue;
                                }
                            }
                        }
                    }
                } else {
                    ev
                };
                rows_of.insert(out.id.clone(), id.clone());
                events.push(out);
            }
            if events.is_empty() {
                continue;
            }
            let r = self.post(sess, "/v1/events", &json!({ "events": events }))?;
            let results = r["results"].as_array().cloned().unwrap_or_default();
            self.with_store(|s| {
                for res in &results {
                    let sid = res["id"].as_str().unwrap_or("");
                    let Some(id) = rows_of.get(sid) else { continue };
                    if res["seq"].is_i64() {
                        s.conn().execute("DELETE FROM outbox WHERE id = ?1", [id])?;
                        sent += 1;
                    } else {
                        let err = res["error"].as_str().unwrap_or("refused");
                        if err.starts_with("e2ee_stale") {
                            stale = true;
                            s.conn()
                                .execute("UPDATE outbox SET sealed = NULL WHERE id = ?1", [id])?;
                            s.conn()
                                .execute("DELETE FROM e2ee_sent WHERE id = ?1", [sid])?;
                            continue;
                        }
                        s.conn().execute(
                            "UPDATE outbox SET error = ?2, attempts = attempts + 1 WHERE id = ?1",
                            params![id, err],
                        )?;
                    }
                }
                Ok(())
            })?;
        }
        Ok((sent, stale))
    }

    /// Applies log entries as the host sent them, in its order. `live`: they
    /// are new, rather than the history of a space being fetched, where this
    /// person may have come and gone before.
    fn apply_entries(
        &self,
        sess: &Session,
        entries: &[Value],
        live: bool,
        notes: &mut Vec<Value>,
    ) -> Result<usize> {
        let mut applied = 0;
        // This person's last coming or going in each space on the page.
        let mut last_of_mine = std::collections::HashMap::new();
        // Added to a space: its history first. The page may already hold
        // its events from before the addition, since being a member now
        // the host sends them all, an earlier removal included.
        if live {
            for (i, raw) in entries.iter().enumerate() {
                let op = &raw["event"]["event"]["op"];
                let space = raw["event"]["event"]["space"].as_str().unwrap_or("");
                if op["account"] != sess.account.as_str() {
                    continue;
                }
                if op["kind"] == "member_remove" {
                    last_of_mine.insert(space, i);
                }
                if op["kind"] == "member_set" {
                    last_of_mine.insert(space, i);
                    if !self.with_store(|s| Ok(s.role(space, &sess.account)?.is_some()))? {
                        let seq = raw["seq"].as_i64().unwrap_or(0);
                        self.backfill(sess, space, seq)?;
                    }
                }
            }
        }
        for (i, raw) in entries.iter().enumerate() {
            let reading = self.read_entry(sess, raw)?;
            let mut left = None;
            if let (true, Reading::Known(e)) = (live, &reading) {
                let space = e.event.event.space.as_str();
                if let Op::MemberRemove { account } = &e.event.event.op {
                    // Not when added again further on.
                    if *account == sess.account && last_of_mine.get(space) == Some(&i) {
                        left = Some(space.to_string());
                    }
                }
            }
            if self.take(sess, raw, reading, None, live, notes)? {
                applied += 1;
            }
            if let Some(space) = left {
                self.with_store(|s| {
                    s.forget_space(&space)?;
                    s.meta_set(&format!("left:{space}"), "1")
                })?;
                self.forget_kept_of(&space)?;
                let _ = self.e2ee_forget(&space);
            }
        }
        Ok(applied)
    }

    /// Caught up with the host: every redacted entry taken on the strength
    /// of a signed delete should by now have met that delete in the log. One
    /// that hasn't means the host vouched for a redaction it never logged.
    fn check_redactions(&self) -> Result<()> {
        self.with_store(|s| {
            let open = s.unconfirmed_redactions()?;
            let known: usize = s
                .meta_get("unconfirmed_redactions")?
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if open.len() > known {
                let n: i64 = s
                    .meta_get("security_warnings")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                s.meta_set("security_warnings", &(n + 1).to_string())?;
                s.meta_set(
                    "last_security_warning",
                    &format!(
                        "redacted event {} was never confirmed by its delete",
                        open.last().map(String::as_str).unwrap_or("")
                    ),
                )?;
            }
            s.meta_set("unconfirmed_redactions", &open.len().to_string())
        })
    }

    /// Applies an entry this version knows. `row`: see [`Client::take`].
    pub(crate) fn apply_one(
        &self,
        sess: &Session,
        raw: &Value,
        e: &LogEntry,
        row: Option<&Kept>,
        live: bool,
        notes: &mut Vec<Value>,
    ) -> Result<Took> {
        if self.with_store(|s| s.has_event(&e.event.id))? {
            return Ok(Took::Already);
        }
        // A sealed event is opened once, in log order: MLS moves on.
        let opened = match row.and_then(|r| r.opened.clone()) {
            _ if e.redacted => Opened::Plain,
            Some(content) => self.e2ee_content(e, content),
            None => self.e2ee_open(e)?,
        };
        let op = match &opened {
            Opened::Plain => None,
            Opened::Words(op) | Opened::Unreadable(op) => Some(op),
            Opened::Newer(content) => return Ok(Took::Keep(Why::Newer, Some(content.clone()))),
        };
        // From the queue, it was verified when it came.
        let res = self.with_store(|s| match row {
            Some(r) if r.why.verified() => s.replica_reapply(e, op, r.why == Why::Replay),
            _ => s.replica_apply_opened(e, op),
        });
        let a = match res {
            Ok(Some(a)) => a,
            Ok(None) => return Ok(Took::Already),
            Err(err) => {
                let words = match &opened {
                    Opened::Words(op) => Some(json!({ "op": op })),
                    _ => None,
                };
                return match self.may_wait(raw, e, row)? {
                    Some(why) => Ok(Took::Keep(why, words)),
                    None => Err(err),
                };
            }
        };
        if let Op::MlsCommit { .. } = &e.event.event.op {
            let again = !live || row.is_some();
            if let Err(err) = self.e2ee_on_commit(sess, e, again) {
                if err.to_string().starts_with("offline") {
                    return Err(err);
                }
                self.with_store(|s| {
                    s.meta_set(
                        "last_e2ee_error",
                        &format!("commit {} (seq {}): {err}", e.event.id, e.seq),
                    )
                })?;
            }
        }
        if e.event.event.author != sess.account && !e.redacted {
            let shown = match op {
                Some(op) => {
                    let mut s = e.event.clone();
                    s.event.op = op.clone();
                    s
                }
                None => e.event.clone(),
            };
            if let Some(n) = self.note_for(sess, &shown, &a)? {
                notes.push(n);
            }
        }
        Ok(Took::Applied)
    }

    /// Fetches a space's log before `upto` and applies it.
    pub(crate) fn backfill(&self, sess: &Session, space: &str, upto: i64) -> Result<()> {
        self.with_store(|s| s.meta_delete(&format!("left:{space}")))?;
        let mut since = 0;
        loop {
            let r = self.get(
                sess,
                &format!("/v1/spaces/{space}/events?since={since}&limit=2000"),
                Duration::from_secs(60),
            )?;
            let entries = r["entries"].as_array().cloned().unwrap_or_default();
            let seq = |e: &Value| e["seq"].as_i64().unwrap_or(0);
            let before: Vec<Value> = entries.iter().filter(|e| seq(e) < upto).cloned().collect();
            self.apply_entries(sess, &before, false, &mut vec![])?;
            if !r["more"].as_bool().unwrap_or(false)
                || entries.last().is_none_or(|e| seq(e) >= upto)
            {
                return Ok(());
            }
            since = entries.last().map(seq).unwrap_or(since);
        }
    }

    /// A notification for an event that concerns this person, if any.
    fn note_for(
        &self,
        sess: &Session,
        ev: &Signed,
        a: &blastfurnace_engine::Applied,
    ) -> Result<Option<Value>> {
        let Some(post) = &a.post else { return Ok(None) };
        self.with_store(|s| {
            let who = s.person(&ev.event.author)?;
            let title: String = s
                .conn()
                .query_row("SELECT title FROM posts WHERE id = ?1", [post], |r| r.get(0))
                .unwrap_or_default();
            let text = |op: &Op| -> String {
                match op {
                    Op::CommentCreate { body, .. } | Op::CommentEdit { body, .. } => blastfurnace_proto::text::preview(body, 160),
                    Op::PostCreate { body, .. } => blastfurnace_proto::text::preview(body, 160),
                    Op::RunSet { summary, .. } => summary.clone().unwrap_or_default(),
                    Op::TaskSet { title, .. } => title.clone(),
                    _ => String::new(),
                }
            };
            // Mentions go by the directory's handle, which for a hidden
            // account isn't the one it signs in with.
            let me = s.person(&sess.account)?.handle;
            let reason = if a.mentions.contains(&me) {
                Some(format!("{} mentioned you", who.name))
            } else if a.reply_to.as_deref() == Some(&sess.account) {
                Some(match &ev.event.op {
                    Op::TaskSet { .. } => format!("{} gave you a task", who.name),
                    Op::RunSet { state, .. } => format!("{} {}", who.name, serde_json::to_value(state)?.as_str().unwrap_or("").replace('_', " ")),
                    _ => format!("{} replied to you", who.name),
                })
            } else {
                None
            };
            Ok(reason.map(|r| {
                json!({ "post": post, "space": a.space, "title": r, "subtitle": title, "body": text(&ev.event.op), "seq": a.seq, "event": ev.id })
            }))
        })
    }

    /// Push the outbox, then pull new events, waiting up to `wait` seconds
    /// for some to arrive. Returns what changed and notifications to show.
    #[must_use = "its notifications are handed over once: show them, or use sync_quiet"]
    pub fn sync(&self, wait: u64) -> Result<Value> {
        let _guard = self
            .sync_lock
            .lock()
            .map_err(|_| anyhow!("sync lock poisoned"))?;
        self.sync_locked(wait, true)
    }

    /// [`Client::sync`] for a caller that doesn't show notifications (an
    /// action that syncs before it reads): they're kept for the next
    /// `sync`.
    pub(crate) fn sync_quiet(&self, wait: u64) -> Result<Value> {
        let _guard = self
            .sync_lock
            .lock()
            .map_err(|_| anyhow!("sync lock poisoned"))?;
        self.sync_locked(wait, false)
    }

    /// Sync now unless a sync is already running (then it will pick changes
    /// up). Its notifications are kept for the next [`Client::sync`].
    pub fn sync_if_idle(&self) -> Result<Option<Value>> {
        match self.sync_lock.try_lock() {
            Ok(_guard) => self.sync_locked(0, false).map(Some),
            Err(_) => Ok(None),
        }
    }

    /// An agent's session (`blastfurnace worker`) ends after the server's
    /// automation lifetime: renew it before then. The old token works a
    /// few minutes more, so nothing in flight breaks.
    fn rotate_if_due(&self) -> Result<()> {
        let due = self
            .with_store(|s| s.meta_get("session_rotate_after"))?
            .and_then(|v| v.parse::<i64>().ok());
        if due.is_none_or(|t| blastfurnace_proto::now_ms() < t) || self.is_server_side() {
            return Ok(());
        }
        let mut sess = self.require_session()?;
        let r = self.post(&sess, "/v1/session/rotate", &json!({}))?;
        sess.token = r["token"].as_str().context("no token")?.to_string();
        self.with_store(|s| {
            match r["session"]["rotate_after"].as_i64() {
                Some(t) => s.meta_set("session_rotate_after", &t.to_string())?,
                None => s.meta_delete("session_rotate_after")?,
            }
            s.meta_set("session", &serde_json::to_string(&sess)?)
        })
    }

    /// The Tools Down order as the server last said it (feature
    /// `tools_down`); none from a server without it.
    pub(crate) fn tools_down_notice(&self) -> Result<Option<Value>> {
        Ok(self
            .with_store(|s| s.meta_get(blastfurnace_engine::TOOLS_DOWN_KEY))?
            .and_then(|v| serde_json::from_str(&v).ok()))
    }

    pub(crate) fn tools_are_down(&self) -> Result<bool> {
        Ok(self.tools_down_notice()?.is_some_and(|t| t["on"] == true))
    }

    /// Keeps the order; whether it changed. Null: the server shows this
    /// account none.
    pub(crate) fn keep_tools_down(&self, v: &Value) -> Result<bool> {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            // For the asker alone, or out of date by the next look.
            for k in ["can_change", "paused_runs", "not_stopped", "resumed_runs"] {
                o.remove(k);
            }
        }
        let old = self.tools_down_notice()?.unwrap_or(Value::Null);
        if old == v || (old.is_null() && v["rev"] == 0) {
            return Ok(false);
        }
        self.with_store(|s| s.meta_set(blastfurnace_engine::TOOLS_DOWN_KEY, &v.to_string()))?;
        Ok(true)
    }

    /// `deliver`: the caller hands the notifications on (an app's own
    /// sync). Otherwise (a sync an action starts before it reads) they are
    /// kept for the next sync that does, so none is lost.
    fn sync_locked(&self, wait: u64, deliver: bool) -> Result<Value> {
        let sess = self.require_session()?;
        self.resume_way(&sess);
        self.return_way(&sess);
        // Something kept for the app: hand it over now, not after the wait.
        let wait = if deliver && self.kept(&sess.account)?.is_some() {
            0
        } else {
            wait
        };
        // A device's first sync reads the whole log: its notifications are
        // old news, not worth keeping.
        let first = self.with_store(|s| s.meta_get("cursor"))?.is_none();
        let mut out = match self.sync_once(wait) {
            // The address it signed in at doesn't answer here (away from the
            // tailnet, say): go on by another the server has.
            Err(e) if e.to_string().starts_with("offline") && self.switch_way(&sess) => {
                self.sync_once(wait)
            }
            r => r,
        }?;
        self.hand_on_notes(&sess.account, &mut out, deliver, first)?;
        Ok(out)
    }

    /// What quiet syncs kept for this account, or None when there's nothing.
    fn kept(&self, account: &str) -> Result<Option<KeptForApp>> {
        Ok(self
            .with_store(|s| s.meta_get(KEPT_NOTES))?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .filter(|v| v["account"] == account)
            .map(|v| KeptForApp {
                notes: v["notes"].as_array().cloned().unwrap_or_default(),
                applied: v["applied"].as_u64().unwrap_or(0),
                tools_down: v["tools_down_changed"].as_bool().unwrap_or(false),
                caps: v["capabilities_changed"].as_bool().unwrap_or(false),
                access: v["access_changed"].as_bool().unwrap_or(false),
                people: v["people_changed"].as_bool().unwrap_or(false),
            })
            .filter(|k| {
                !k.notes.is_empty()
                    || k.applied > 0
                    || k.tools_down
                    || k.caps
                    || k.access
                    || k.people
            }))
    }

    /// A kept note whose event was deleted since, or whose space this
    /// device has forgotten (left, removed), isn't shown.
    fn still_there(&self, note: &Value) -> bool {
        let Some(id) = note["event"].as_str() else {
            return true;
        };
        self.with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT 1 FROM events WHERE id = ?1 AND redacted = 0
                       AND space IN (SELECT id FROM spaces)",
                    [id],
                    |_| Ok(()),
                )
                .is_ok())
        })
        .unwrap_or(false)
    }

    /// Drops the kept notes of a space this device forgets.
    pub(crate) fn forget_kept_of(&self, space: &str) -> Result<()> {
        self.with_store(|s| {
            let Some(mut v) = s
                .meta_get(KEPT_NOTES)?
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            else {
                return Ok(());
            };
            if let Some(n) = v["notes"].as_array_mut() {
                n.retain(|x| x["space"] != space);
            }
            s.meta_set(KEPT_NOTES, &v.to_string())
        })
    }

    /// A sync whose caller doesn't show its result (a quiet one) keeps its
    /// notifications, how many events it applied and whether the emergency
    /// stop, the capabilities or the account's access changed; the next sync that does show it
    /// hands them over (notes oldest first, still-current ones only) and
    /// counts those events in its `applied`, so the app knows to refresh.
    /// Kept for the account they were made for only, and the newest
    /// [`KEPT_NOTES_MAX`] notes at most. A quiet `first` sync (a new
    /// device's, which reads the whole log) keeps no notes.
    fn hand_on_notes(
        &self,
        account: &str,
        out: &mut Value,
        deliver: bool,
        first: bool,
    ) -> Result<()> {
        let new = if first && !deliver {
            vec![]
        } else {
            out["notifications"].as_array().cloned().unwrap_or_default()
        };
        let applied = out["applied"].as_u64().unwrap_or(0);
        let down = out["tools_down_changed"].as_bool().unwrap_or(false);
        let caps = out["capabilities_changed"].as_bool().unwrap_or(false);
        let access = out["access_changed"].as_bool().unwrap_or(false);
        let people = out["people_changed"].as_bool().unwrap_or(false);
        let kept = self.kept(account)?;
        if deliver {
            if let Some(k) = kept {
                let mut all: Vec<Value> = k
                    .notes
                    .into_iter()
                    .filter(|n| self.still_there(n))
                    .collect();
                all.extend(new);
                out["notifications"] = Value::Array(all);
                out["applied"] = json!(applied + k.applied);
                out["tools_down_changed"] = json!(down || k.tools_down);
                out["capabilities_changed"] = json!(caps || k.caps);
                out["access_changed"] = json!(access || k.access);
                out["people_changed"] = json!(people || k.people);
                self.with_store(|s| s.meta_delete(KEPT_NOTES))?;
            }
            return Ok(());
        }
        if new.is_empty() && applied == 0 && !down && !caps && !access && !people {
            return Ok(());
        }
        let k = kept.unwrap_or_default();
        let mut all = k.notes;
        all.extend(new);
        let skip = all.len().saturating_sub(KEPT_NOTES_MAX);
        let all: Vec<Value> = all.into_iter().skip(skip).collect();
        let v = json!({
            "account": account, "notes": all, "applied": k.applied + applied,
            "tools_down_changed": k.tools_down || down, "capabilities_changed": k.caps || caps,
            "access_changed": k.access || access, "people_changed": k.people || people,
        })
        .to_string();
        self.with_store(|s| s.meta_set(KEPT_NOTES, &v))?;
        Ok(())
    }

    fn sync_once(&self, wait: u64) -> Result<Value> {
        if let Err(e) = self.rotate_if_due() {
            if e.to_string().starts_with("signed_out:") {
                return Err(e);
            }
            eprintln!("session rotation: {e:#}");
        }
        let sess = self.require_session()?;
        let caught_up = self.catch_up(&sess)?;
        // Scheduled messages held on this device (encrypted spaces) whose
        // time has come go out with this push.
        if let Err(e) = crate::everyday::release_held(self) {
            eprintln!("held messages: {e:#}");
        }
        // More of your repeating messages, signed ahead.
        if let Err(e) = crate::scheduled::top_up(self, &sess) {
            eprintln!("repeating messages: {e:#}");
        }
        // Jobs to yourself written offline (feature `machines.jobs`).
        if let Err(e) = crate::jobs::send_held(self, &sess) {
            eprintln!("held jobs: {e:#}");
        }
        let (mut pushed, stale) = self.push_inner(&sess)?;
        let mut applied = 0;
        let mut notes = Vec::new();
        let mut caps_changed = false;
        let mut down_changed = false;
        let mut access_changed = false;
        let mut people_changed = false;
        let mut wait = if pushed > 0 { 0 } else { wait.min(55) };
        // A second round when an MLS commit or a stale refusal needs the
        // outbox sent again and the space's state brought up to date.
        for round in 0..2 {
            loop {
                let (cursor, dirv) = self.with_store(|s| {
                    Ok((
                        s.meta_get("cursor")?
                            .and_then(|v| v.parse::<i64>().ok())
                            .unwrap_or(0),
                        // A replica from before `via` was kept reads the directory again.
                        s.meta_get(blastfurnace_engine::DEVICE_VIA_KEY)?
                            .and(s.meta_get("directory_version")?)
                            .and_then(|v| v.parse::<i64>().ok())
                            .unwrap_or(-1),
                    ))
                })?;
                let r = self.get(
                    &sess,
                    &format!(
                        "/v1/events?since={cursor}&wait={wait}&limit=500&tools_down={}&access={}{}",
                        self.tools_down_notice()?
                            .map_or(0, |t| t["rev"].as_i64().unwrap_or(0)),
                        self.access_rev(&sess)?,
                        // Not while it's unknown: every answer would come at once.
                        if dirv >= 0 {
                            format!("&directory={dirv}")
                        } else {
                            String::new()
                        }
                    ),
                    Duration::from_secs(wait + 20),
                )?;
                if r["directory_version"].as_i64().unwrap_or(0) != dirv {
                    self.refresh_directory(&sess)?;
                    people_changed = true;
                }
                // User groups and keywords, for the lanes: every few minutes.
                let mine_at: i64 = self
                    .with_store(|s| s.meta_get("chat_mine_at"))?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                if blastfurnace_proto::now_ms() - mine_at > 5 * 60_000 {
                    let _ = self.with_store(|s| {
                        s.meta_set("chat_mine_at", &blastfurnace_proto::now_ms().to_string())
                    });
                    let _ = crate::chat::refresh_mine(self);
                }
                if r.get("tools_down").is_some() && self.keep_tools_down(&r["tools_down"])? {
                    down_changed = true;
                }
                if let Some(d) = r["capabilities"].as_str() {
                    let known = self.with_store(|s| s.meta_get("capabilities_digest"))?;
                    if known.as_deref() != Some(d) {
                        self.refresh_capabilities(&sess.server)?;
                        caps_changed = true;
                    }
                }
                self.refresh_ways_if_due(&sess);
                let entries = r["entries"].as_array().map_or(&[][..], Vec::as_slice);
                applied += self.apply_entries(&sess, entries, true, &mut notes)?;
                if self.keep_access(&sess, &r["access"])? {
                    access_changed = true;
                }
                let next = r["next"].as_i64().unwrap_or(cursor);
                self.with_store(|s| {
                    s.meta_set("cursor", &next.max(cursor).to_string())?;
                    s.meta_set("last_sync", &blastfurnace_proto::now_ms().to_string())
                })?;
                if !r["more"].as_bool().unwrap_or(false) {
                    break;
                }
                wait = 0;
            }

            if applied > 0 || people_changed {
                self.with_store(|s| {
                    let (_, hidden) = Client::hidden_accounts(s)?;
                    s.rename_direct_messages(&hidden)
                })?;
            }
            self.check_redactions()?;
            if round == 1 {
                break;
            }
            // Encrypted spaces: key packages, and groups in step with
            // members. Events refused as stale, or waiting for a commit, go
            // again.
            let committed = match self.e2ee_after_sync(&sess) {
                Ok(c) => c,
                Err(e) if e.to_string().starts_with("offline") => false,
                Err(e) => {
                    self.with_store(|s| s.meta_set("last_e2ee_error", &e.to_string()))?;
                    false
                }
            };
            if !(committed || stale) {
                break;
            }
            pushed += self.push_inner(&sess)?.0;
            wait = 0;
        }
        // Read, follow and snooze from other devices. A failure here
        // mustn't fail the sync of the events themselves.
        let read_marks = match self.sync_readstate(&sess) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("readstate sync: {e:#}");
                0
            }
        };
        // Mutes, folders and settings from other devices: as cheap as the
        // read state when nothing changed.
        if let Err(e) = crate::everyday::refresh_personal(self, false) {
            if !e.to_string().starts_with("offline") {
                eprintln!("personal sync: {e:#}");
            }
        }
        // Secrets given to runs that have ended since.
        if let Err(e) = crate::secrets::tidy(self) {
            eprintln!("secrets: {e:#}");
        }
        // What the server is too old for, once.
        if let Err(e) = crate::needs::tell(self, &sess) {
            if !e.to_string().starts_with("offline") {
                eprintln!("needs: {e:#}");
            }
        }
        let (pending, failed) = self.pending_count()?;
        let mut out = json!({ "pushed": pushed, "applied": applied + usize::from(caught_up), "notifications": notes, "pending": pending, "failed": failed, "capabilities_changed": caps_changed, "tools_down_changed": down_changed, "access_changed": access_changed, "people_changed": people_changed, "read_marks": read_marks });
        self.tell_newer(&mut out)?;
        Ok(out)
    }
}

/// Where notifications wait that a sync brought but nobody was shown.
pub(crate) const KEPT_NOTES: &str = "kept_notifications";

/// What quiet syncs kept for the next sync an app sees.
#[derive(Default)]
struct KeptForApp {
    notes: Vec<Value>,
    applied: u64,
    tools_down: bool,
    caps: bool,
    access: bool,
    people: bool,
}
/// The most kept: a device away for long shows the newest.
const KEPT_NOTES_MAX: usize = 200;

pub(crate) fn device_name() -> String {
    let host = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "This device".into());
    format!("Blastfurnace on {host}")
}

/// Deletes the stored session if its token is `token`. One statement, so a
/// session stored meanwhile by another thread is never the one deleted.
pub(crate) fn forget_session_if(s: &blastfurnace_engine::Store, token: &str) -> Result<()> {
    if let Some(j) = s.meta_get("session")? {
        let same = serde_json::from_str::<Session>(&j).is_ok_and(|x| x.token == token);
        if same {
            s.conn()
                .execute("DELETE FROM meta WHERE k = 'session' AND v = ?1", [&j])?;
        }
    }
    Ok(())
}
