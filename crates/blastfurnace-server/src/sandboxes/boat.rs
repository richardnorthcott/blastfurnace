// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Boat (<https://boat.dev>): cloud Ubuntu machines by the second, through
//! its HTTP API (<https://docs.boat.dev/api/v1.md>).
//!
//! Each sandbox is made with `noEnv` (none of the Boat account's own
//! secrets go on it), `snapshots: false` and `monitoring: false` (Boat
//! keeps no copy of its disk, commands or output), a time after which Boat
//! stops it by itself, and labels that say it's ours. Where the plan and
//! the key allow it, only Boat can reach it (`inbound: boat-only`). At the
//! end it's deleted, not stopped: Boat keeps a stopped one's disk.
//!
//! Answers can hold addresses with secrets in them (`desktopUrl`), so no
//! answer is ever logged or passed on.

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine as _;
use blastfurnace_client::sandbox::{
    Cmd, CreateError, Deleted, Output, Provider, Size, Spec, Status,
};
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::time::Duration;

pub const BASE: &str = "https://boat.dev/api/v1";
/// Who made a sandbox (this server), and our id for it.
const LABEL_SERVER: &str = "blastfurnace.server";
const LABEL_SANDBOX: &str = "blastfurnace.sandbox";
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

pub struct Boat {
    http: Client,
    base: String,
    key: String,
    instance: String,
    /// The plan and the key let us close the sandbox to everyone but Boat.
    inbound: bool,
}

/// What Boat said no with.
#[derive(Debug)]
pub struct Refusal {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let m: String = self.message.chars().take(200).collect();
        write!(f, "Boat refused ({}): {m}", self.code)
    }
}

impl std::error::Error for Refusal {}

/// The address of Boat's API: its own, or a stand-in on this machine in
/// debug builds.
pub fn check_base(base: &str) -> Result<()> {
    ensure!(
        base == BASE || (cfg!(debug_assertions) && base.starts_with("http://127.0.0.1:")),
        "invalid: base is only for tests"
    );
    Ok(())
}

impl Boat {
    pub fn new(base: &str, key: &str, instance: &str, inbound: bool) -> Result<Self> {
        check_base(base)?;
        Ok(Self {
            http: Client::builder()
                .user_agent(concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")))
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(90))
                .build()?,
            base: base.trim_end_matches('/').into(),
            key: key.into(),
            instance: instance.into(),
            inbound,
        })
    }

    fn at(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Sends a request. A refusal is a [`Refusal`]; anything else that goes
    /// wrong means we don't know whether Boat did it.
    fn send(&self, rb: RequestBuilder) -> Result<Value> {
        let resp = rb.bearer_auth(&self.key).send().map_err(|e| {
            anyhow!(
                "Boat didn't answer{}",
                if e.is_timeout() { " in time" } else { "" }
            )
        })?;
        let status = resp.status().as_u16();
        let v: Value = resp
            .json()
            .map_err(|_| anyhow!("Boat's answer can't be read ({status})"))?;
        if (200..300).contains(&status) {
            return Ok(v);
        }
        let pick = |k: &str| {
            v["error"][k]
                .as_str()
                .or(v[k].as_str())
                .unwrap_or("")
                .to_string()
        };
        let r = Refusal {
            status,
            code: pick("code"),
            message: pick("message"),
        };
        if status >= 500 {
            bail!("Boat had a problem ({status} {})", r.code);
        }
        Err(r.into())
    }

    /// Checks the key, and what its plan lets us do: whether the sandboxes
    /// can be closed to the internet.
    pub fn check(&self) -> Result<Value> {
        let v = self.send(self.http.get(self.at("/limits?include=features")))?;
        // `data` or the answer itself: both are in Boat's own examples.
        let l = if v["limits"].is_object() {
            &v["limits"]
        } else {
            &v
        };
        let has = |k: &str| {
            l["features"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|f| f["key"] == k && (f["available"] == true || f["kept"] == true))
        };
        Ok(json!({
            "inbound": has("networkControls"),
            "can_start": l["canStart"].as_bool().unwrap_or(true),
        }))
    }

    fn try_create(&self, spec: &Spec, inbound: bool) -> Result<Value> {
        let mut b = json!({
            "name": format!("blastfurnace {}", spec.tag),
            "type": spec.size,
            "ttlSeconds": spec.lifetime_s.clamp(60, 2_592_000),
            "labels": { LABEL_SERVER: self.instance, LABEL_SANDBOX: spec.tag },
            "noEnv": true,
            "snapshots": false,
            "monitoring": false,
        });
        if inbound {
            b["network"] = json!({ "inbound": "boat-only" });
        }
        self.send(
            self.http
                .post(self.at("/sandboxes"))
                // The same key answers the same sandbox, for 24 hours.
                .header(
                    "Idempotency-Key",
                    format!("{}{}", spec.tag, if inbound { "-closed" } else { "" }),
                )
                .json(&b),
        )
    }
}

fn refusal(e: &anyhow::Error) -> Option<&Refusal> {
    e.downcast_ref()
}

impl Provider for Boat {
    fn kind(&self) -> &'static str {
        "boat"
    }

    /// <https://docs.boat.dev/pricing.md>, read on 2026-12-21: by the
    /// second, only while it runs.
    fn sizes(&self) -> Vec<Size> {
        sizes()
    }

    fn home(&self) -> String {
        "/home/user".into()
    }

    fn create(&self, spec: &Spec) -> Result<String, CreateError> {
        if spec.offline {
            return Err(CreateError::Refused(anyhow!(
                "unsupported: a Boat sandbox with no network isn't offered"
            )));
        }
        let mut r = self.try_create(spec, self.inbound);
        if self.inbound
            && r.as_ref().err().and_then(refusal).is_some_and(|x| {
                x.status == 403
                    && matches!(
                        x.code.as_str(),
                        "plan_required" | "api_key_action_forbidden"
                    )
            })
        {
            // The plan changed since we looked: nothing was made.
            r = self.try_create(spec, false);
        }
        match r {
            Ok(v) => v["sandbox"]["id"]
                .as_str()
                .filter(|id| ok_id(id))
                .map(str::to_string)
                .ok_or_else(|| CreateError::Unsure(anyhow!("Boat didn't name the sandbox"))),
            // Another request with the same key is still under way.
            Err(e) if refusal(&e).is_some_and(|r| !matches!(r.status, 408 | 409)) => {
                Err(CreateError::Refused(e))
            }
            Err(e) => Err(CreateError::Unsure(e)),
        }
    }

    fn find(&self, tag: &str) -> Result<Option<String>> {
        Ok(self
            .list()?
            .into_iter()
            .find(|(_, t)| t == tag)
            .map(|(id, _)| id))
    }

    fn list(&self) -> Result<Vec<(String, String)>> {
        let mut out = vec![];
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let mut rb = self.http.get(self.at("/sandboxes")).query(&[
                ("limit", "200"),
                ("label", &format!("{LABEL_SERVER}={}", self.instance)),
            ]);
            if let Some(c) = &cursor {
                rb = rb.query(&[("cursor", c)]);
            }
            let v = self.send(rb)?;
            for x in v["sandboxes"].as_array().context("Boat sent no list")? {
                // Checked again here: what isn't ours is never touched.
                if x["labels"][LABEL_SERVER] == self.instance.as_str() {
                    if let (Some(id), Some(tag)) =
                        (x["id"].as_str(), x["labels"][LABEL_SANDBOX].as_str())
                    {
                        if ok_id(id) {
                            out.push((id.to_string(), tag.to_string()));
                        }
                    }
                }
            }
            if v["pageInfo"]["hasMore"] != true {
                return Ok(out);
            }
            cursor = v["pageInfo"]["nextCursor"].as_str().map(str::to_string);
            ensure!(cursor.is_some(), "Boat's list is cut off");
        }
        bail!("Boat's list is too long")
    }

    fn status(&self, id: &str) -> Result<Status> {
        let v = match self.send(self.http.get(self.at(&format!("/sandboxes/{id}")))) {
            Ok(v) => v,
            Err(e) if refusal(&e).is_some_and(|r| r.status == 404) => return Ok(Status::Missing),
            Err(e) => return Err(e),
        };
        let x = if v["sandbox"].is_object() {
            &v["sandbox"]
        } else {
            &v
        };
        Ok(match x["state"].as_str().unwrap_or("") {
            "ready" | "idle" | "running" => Status::Ready,
            "init" | "provisioning" | "provisioned" | "cloning" => Status::Starting,
            s @ ("archiving" | "archived" | "cancelled" | "error") => Status::Stopped(s.into()),
            s => bail!("Boat says the sandbox is {s:?}, which this server doesn't know"),
        })
    }

    fn run(&self, id: &str, cmd: &Cmd) -> Result<Output> {
        let t = cmd.timeout_s.clamp(1, 600);
        let env: serde_json::Map<String, Value> =
            cmd.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let v = self.send(
            self.http
                .post(self.at(&format!("/sandboxes/{id}/commands")))
                .timeout(Duration::from_secs(t + 75))
                .json(&json!({
                    "command": cmd.script, "env": env, "timeoutSeconds": t,
                    "stdin": String::from_utf8_lossy(&cmd.stdin),
                })),
        )?;
        ensure!(v["timedOut"] != true, "a step in the sandbox took too long");
        Ok(Output {
            code: v["exitCode"].as_i64().unwrap_or(-1) as i32,
            stdout: v["stdout"].as_str().unwrap_or("").into(),
            stderr: v["stderr"].as_str().unwrap_or("").into(),
        })
    }

    fn start(&self, id: &str, cmd: &Cmd) -> Result<String> {
        let env: serde_json::Map<String, Value> =
            cmd.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let v = self.send(
            self.http
                .post(self.at(&format!("/sandboxes/{id}/commands")))
                .json(&json!({ "command": cmd.script, "env": env, "detached": true })),
        )?;
        v["processId"]
            .as_i64()
            .map(|p| p.to_string())
            .context("Boat didn't start the agent")
    }

    fn poll(&self, id: &str, handle: &str) -> Result<Option<i32>> {
        let handle: i64 = handle.parse()?;
        let v = self.send(
            self.http
                .get(self.at(&format!("/sandboxes/{id}/commands/{handle}")))
                .query(&[("tailBytes", "1")]),
        )?;
        Ok(match v["status"].as_str() {
            Some("running") => None,
            Some("lost") => Some(-1),
            _ if v["running"] == true => None,
            _ => Some(v["exitCode"].as_i64().unwrap_or(-1) as i32),
        })
    }

    fn kill(&self, id: &str, handle: &str) -> Result<()> {
        let handle: i64 = handle.parse()?;
        match self.send(
            self.http
                .delete(self.at(&format!("/sandboxes/{id}/commands/{handle}"))),
        ) {
            Err(e) if refusal(&e).is_none() => Err(e),
            _ => Ok(()),
        }
    }

    fn put(&self, id: &str, path: &str, bytes: &[u8]) -> Result<()> {
        self.send(
            self.http
                .put(self.at(&format!("/sandboxes/{id}/files")))
                .timeout(Duration::from_secs(180))
                .json(&json!({ "path": path, "content": B64.encode(bytes), "encoding": "base64" })),
        )
        .map(|_| ())
    }

    fn get(&self, id: &str, path: &str, max: usize) -> Result<Option<Vec<u8>>> {
        let v = match self.send(
            self.http
                .get(self.at(&format!("/sandboxes/{id}/files")))
                .timeout(Duration::from_secs(180))
                .query(&[("path", path), ("encoding", "base64")]),
        ) {
            Ok(v) => v,
            Err(e) if refusal(&e).is_some_and(|r| r.status == 413) => return Ok(None),
            Err(e) => return Err(e),
        };
        let b = B64
            .decode(v["content"].as_str().context("Boat sent no file")?)
            .context("Boat's file can't be read")?;
        Ok((b.len() <= max).then_some(b))
    }

    fn extend(&self, id: &str, lifetime_s: u64) -> Result<()> {
        self.send(
            self.http
                .patch(self.at(&format!("/sandboxes/{id}")))
                .json(&json!({ "ttlSeconds": lifetime_s.clamp(60, 2_592_000) })),
        )
        .map(|_| ())
    }

    fn stop(&self, id: &str) -> Result<()> {
        self.send(self.http.post(self.at(&format!("/sandboxes/{id}/stop"))))
            .map(|_| ())
    }

    fn delete(&self, id: &str, pending: Option<&str>) -> Result<Deleted> {
        if let Some(op) = pending {
            let v = self.send(
                self.http
                    .get(self.at(&format!("/deletion-operations/{op}"))),
            )?;
            return done(&v, op);
        }
        match self.send(
            self.http
                .delete(self.at(&format!("/sandboxes/{id}")))
                // Boat wants the id said twice for a delete that is final.
                .header("X-Ascii-Confirm-Delete", id),
        ) {
            Ok(v) => {
                let op = v["operation"]["id"]
                    .as_str()
                    .filter(|o| o.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                    .context("Boat didn't say how to follow the deletion")?
                    .to_string();
                done(&v, &op)
            }
            Err(e) if refusal(&e).is_some_and(|r| r.status == 404) => Ok(Deleted::Confirmed),
            Err(e) => Err(e),
        }
    }

    fn charge(&self, id: &str) -> Result<Option<i64>> {
        let v = self.send(self.http.get(self.at(&format!("/sandboxes/{id}/usage"))))?;
        if v["running"] == true {
            return Ok(None);
        }
        Ok(v["dollars"]
            .as_f64()
            .filter(|d| d.is_finite() && *d >= 0.0 && *d < 1e6)
            .map(|d| (d * 1e6).round() as i64))
    }
}

fn done(v: &Value, op: &str) -> Result<Deleted> {
    Ok(match v["operation"]["status"].as_str().unwrap_or("") {
        "completed" => Deleted::Confirmed,
        "pending" | "processing" => Deleted::Pending(op.into()),
        "blocked" => bail!("Boat can't delete the sandbox yet (it says it's blocked)"),
        s => bail!("Boat's deletion is {s:?}"),
    })
}

/// Boat's ids, before one goes into an address.
fn ok_id(id: &str) -> bool {
    id.starts_with("bx_") && id.len() <= 40 && id[3..].bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn sizes() -> Vec<Size> {
    [
        ("small", "Small", 2.0, 4.0, 18_000),
        ("default", "Standard", 4.0, 8.0, 36_000),
        ("large", "Large", 8.0, 16.0, 72_000),
        ("xlarge", "Extra large", 16.0, 32.0, 200_000),
    ]
    .into_iter()
    .map(|(id, label, cpus, memory_gb, p)| Size {
        id: id.into(),
        label: label.into(),
        cpus,
        memory_gb,
        micros_per_hour: Some(p),
    })
    .collect()
}
