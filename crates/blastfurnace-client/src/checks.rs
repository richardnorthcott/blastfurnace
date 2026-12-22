// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Run checks (feature `run.checks`): agents record what they checked
//! (tests, builds, UI walkthroughs) with evidence such as screen
//! recordings, as signed `run_check` events; people read them back, each
//! verified against its signature, and fetch evidence checked against the
//! SHA-256 the signed record states.

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_engine::CheckInput;
use blastfurnace_proto::CheckEvidence;
use serde_json::{json, Value};

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("invalid: {k} is required"))
}

/// The kind of evidence a file's type suggests.
fn kind_for(mime: &str) -> &'static str {
    if mime.starts_with("video/") {
        "video"
    } else if mime.starts_with("image/") {
        "screenshot"
    } else if mime.starts_with("text/") {
        "log"
    } else {
        "file"
    }
}

fn path_enc(v: &str) -> String {
    let mut o = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

impl Client {
    /// One piece of evidence from a request: a file on this device
    /// (`local_file`, uploaded first), an `f_` id or file object (`file`),
    /// or a link (`url`). Fills in sha256, size and type from the upload.
    fn evidence_from(&self, space: &str, v: &Value) -> Result<CheckEvidence> {
        if ["local_file", "file", "poster"]
            .iter()
            .any(|k| !v[*k].is_null())
        {
            self.may_hold_files(space)?;
        }
        let mut v = v.clone();
        let local = v
            .get("local_file")
            .and_then(Value::as_str)
            .map(str::to_string);
        let file_given = v.get("file").filter(|f| !f.is_null()).cloned();
        if let Some(o) = v.as_object_mut() {
            o.remove("local_file");
        }
        let fref = match (local, file_given) {
            (Some(_), _) if self.is_server_side() => bail!(
                "forbidden: local_file names a file on the server's machine; upload it (POST /v1/files/uploads) and give its f_ id as file"
            ),
            (Some(path), _) => {
                let sess = self.require_session()?;
                let up = self.file_upload(&sess, &path, None, v["mime"].as_str())?;
                Some(serde_json::from_value::<blastfurnace_proto::FileRef>(up["file"].clone())?)
            }
            (None, Some(f)) if f.is_object() || f.as_str().is_some_and(|x| x.starts_with("f_")) => {
                let sess = self.require_session()?;
                Some(self.file_ref(&sess, &f)?)
            }
            (None, Some(_)) => bail!("invalid: evidence file is an f_ id; a path on this device goes in local_file"),
            (None, None) => None,
        };
        if let Some(f) = &fref {
            v["file"] = json!(f.id);
            v["sha256"] = json!(f.sha256);
            v["size"] = json!(f.size);
            v["mime"] = json!(f.mime);
            if v["kind"].as_str().is_none_or(str::is_empty) {
                v["kind"] = json!(kind_for(&f.mime));
            }
            if v["title"].as_str().is_none_or(str::is_empty) {
                v["title"] = json!(f.name);
            }
        } else if v["kind"].as_str().is_none_or(str::is_empty) && v.get("url").is_some() {
            v["kind"] = json!("url");
        }
        if let Some(p) = v.get("poster").and_then(Value::as_str).map(str::to_string) {
            if !p.starts_with("f_") {
                if self.is_server_side() {
                    bail!("forbidden: a poster here is an f_ id");
                }
                let sess = self.require_session()?;
                let up = self.file_upload(&sess, &p, None, None)?;
                v["poster"] = up["file"]["id"].clone();
            }
        }
        serde_json::from_value(v).map_err(|e| anyhow!("invalid: evidence: {e}"))
    }

    /// Records (or changes) a check, uploading evidence files first.
    fn record_check(&self, r: &Value) -> Result<Value> {
        let sess = self.require_session()?;
        let run = s(r, "run")?;
        // Check the right to record before uploading anything.
        let space = self.with_store(|st| st.may_record_check(&sess.account, &sess.device, run))?;
        let mut input = r.clone();
        let evidence: Vec<CheckEvidence> = match r.get("evidence") {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(a)) => a
                .iter()
                .map(|e| self.evidence_from(&space, e))
                .collect::<Result<_>>()?,
            Some(e) => vec![self.evidence_from(&space, e)?],
        };
        input["evidence"] = json!(evidence);
        if input.get("id").is_none() {
            if let Some(c) = r.get("check").filter(|c| c.is_string()) {
                input["id"] = c.clone();
            }
        }
        let input: CheckInput = serde_json::from_value(input).map_err(|e| {
            anyhow!("invalid: a check is {{run, name, kind, status, id?, summary?, command?, started_at?, finished_at?, counts?, evidence?}}: {e}")
        })?;
        let plan =
            self.with_store(|st| st.plan_run_check(&sess.account, &sess.device, run, input))?;
        self.submit_plan(plan)
    }

    /// Adds a piece of evidence to a check already recorded, signing the
    /// check again with it.
    fn attach_evidence(&self, r: &Value) -> Result<Value> {
        let sess = self.require_session()?;
        let run = s(r, "run")?;
        let check = s(r, "check")?;
        let all = self.with_store(|st| st.run_checks(&sess.account, run))?;
        let c = all
            .checks
            .iter()
            .find(|c| c.id == check)
            .ok_or_else(|| anyhow!("not found: no check {check} on this run"))?;
        let mut ev = r.clone();
        if let Some(o) = ev.as_object_mut() {
            o.remove("run");
            o.remove("check");
        }
        let space = self.with_store(|st| st.may_record_check(&sess.account, &sess.device, run))?;
        let e = self.evidence_from(&space, &ev)?;
        let mut evidence = c.evidence.clone();
        evidence.retain(|x| e.file.is_none() || x.file != e.file);
        evidence.push(e);
        let index = evidence.len() - 1;
        let input = CheckInput {
            id: Some(c.id.clone()),
            name: c.name.clone(),
            kind: c.kind.clone(),
            status: c.status.clone(),
            summary: c.summary.clone(),
            command: c.command.clone(),
            started_at: c.started_at,
            finished_at: c.finished_at,
            counts: c.counts,
            evidence,
        };
        let plan =
            self.with_store(|st| st.plan_run_check(&sess.account, &sess.device, run, input))?;
        let mut out = self.submit_plan(plan)?;
        out["evidence"] = json!(index);
        Ok(out)
    }
}

/// Runs a run-check action.
pub(crate) fn action(c: &Client, name: &str, r: &Value) -> Result<Value> {
    match name {
        "run_check" | "record_check" => c.record_check(r),
        "attach_evidence" => c.attach_evidence(r),
        "run_checks" => {
            let sess = c.require_session()?;
            let run = s(r, "run")?;
            c.with_store(|st| Ok(serde_json::to_value(st.run_checks(&sess.account, run)?)?))
        }
        "file_url" => {
            let sess = c.require_session()?;
            let mut body = json!({});
            if let Some(t) = r["ttl"].as_u64() {
                body["ttl"] = json!(t);
            }
            c.post(
                &sess,
                &format!("/v1/files/{}/url", path_enc(s(r, "file")?)),
                &body,
            )
        }
        "evidence_fetch" => {
            let sess = c.require_session()?;
            let run = s(r, "run")?;
            let check = s(r, "check")?;
            let i = r["evidence"].as_u64().unwrap_or(0) as usize;
            let all = c.with_store(|st| st.run_checks(&sess.account, run))?;
            let ck = all
                .checks
                .iter()
                .find(|x| x.id == check)
                .ok_or_else(|| anyhow!("not found: no check {check} on this run"))?;
            let e = ck
                .evidence
                .get(i)
                .ok_or_else(|| anyhow!("not found: the check has no evidence {i}"))?;
            if !ck.signature_ok {
                bail!("invalid: check {check}'s record doesn't match its signature; its evidence isn't fetched");
            }
            let file = e
                .file
                .as_deref()
                .context("invalid: that evidence is a link, not a file")?;
            let mut out = c.file_download(
                &sess,
                file,
                s(r, "to")?,
                None,
                e.sha256.as_deref(),
                r["allow_code"].as_bool().unwrap_or(false),
            )?;
            out["evidence"] = json!(e);
            Ok(out)
        }
        _ => bail!("unknown action {name}"),
    }
}
