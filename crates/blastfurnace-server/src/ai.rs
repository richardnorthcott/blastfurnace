// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server's own AI, separate from each app's. When it's set, the server
//! is a node too: its agent account (@furnace) offers to run Apprentices in
//! every space it's a member of, and answers runs placed on it with this AI.
//! Like any node, it can hand a run on to another machine.
//!
//! The setting lives in the encrypted database; the API key never leaves it
//! (admins see only whether one is set).

use crate::{db, Shared};
use anyhow::{bail, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, Event, Op, RunState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiConfig {
    /// "off", "claude", or "openai" (any OpenAI-compatible server, local or not).
    pub provider: String,
    #[serde(default)]
    pub model: String,
    /// For openai: the base URL, e.g. http://localhost:11434/v1.
    #[serde(default)]
    pub endpoint: String,
}

impl AiConfig {
    pub fn enabled(&self) -> bool {
        matches!(self.provider.as_str(), "claude" | "openai")
    }
    pub fn runner(&self) -> &'static str {
        match self.provider.as_str() {
            "claude" => "claude",
            "openai" => "openai-compatible",
            _ => "none",
        }
    }
}

pub fn get(s: &Store) -> Result<AiConfig> {
    Ok(s.meta_get("ai")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_else(|| AiConfig {
            provider: "off".into(),
            ..Default::default()
        }))
}

pub fn has_key(s: &Store) -> Result<bool> {
    Ok(s.meta_get("ai_key")?.is_some_and(|k| !k.is_empty()))
}

/// Change the setting. `key`: None keeps it, Some("") forgets it.
pub fn set(s: &Store, actor: &str, cfg: &AiConfig, key: Option<&str>) -> Result<()> {
    if !matches!(cfg.provider.as_str(), "off" | "claude" | "openai") {
        bail!("invalid: provider is off, claude or openai");
    }
    if cfg.provider == "openai"
        && !(cfg.endpoint.starts_with("http://") || cfg.endpoint.starts_with("https://"))
    {
        bail!("invalid: an OpenAI-compatible provider needs endpoint=http(s)://…");
    }
    anyhow::ensure!(
        cfg.model.len() <= 200 && cfg.endpoint.len() <= 500,
        "invalid: too long"
    );
    s.meta_set("ai", &serde_json::to_string(cfg)?)?;
    if let Some(k) = key {
        s.meta_set("ai_key", k.trim())?;
    }
    db::audit(
        s,
        actor,
        "ai_changed",
        &format!("{} {}", cfg.provider, cfg.model),
    )?;
    Ok(())
}

pub fn public(s: &Store) -> Result<Value> {
    let c = get(s)?;
    Ok(
        json!({ "provider": c.provider, "model": c.model, "endpoint": c.endpoint, "has_key": has_key(s)? }),
    )
}

/// What a call used, for Spend.
pub struct Usage {
    pub vendor: String,
    pub model: String,
    pub input: i64,
    pub output: i64,
}

async fn complete(
    cfg: &AiConfig,
    key: &str,
    system: &str,
    prompt: &str,
) -> Result<(String, Usage)> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .build()?;
    match cfg.provider.as_str() {
        "claude" => {
            let model = if cfg.model.is_empty() {
                "claude-sonnet-5-5"
            } else {
                &cfg.model
            };
            let r = http
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({"model": model, "max_tokens": 2048, "system": system, "messages": [{"role": "user", "content": prompt}]}))
                .send()
                .await?;
            let ok = r.status().is_success();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            if !ok {
                bail!(
                    "the AI said: {}",
                    v["error"]["message"].as_str().unwrap_or("error")
                );
            }
            let text = v["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["text"].as_str())
                .collect();
            Ok((
                text,
                Usage {
                    vendor: "Anthropic".into(),
                    model: v["model"].as_str().unwrap_or(model).to_string(),
                    input: v["usage"]["input_tokens"].as_i64().unwrap_or(0),
                    output: v["usage"]["output_tokens"].as_i64().unwrap_or(0),
                },
            ))
        }
        "openai" => {
            let url = format!("{}/chat/completions", cfg.endpoint.trim_end_matches('/'));
            let mut req = http.post(url).json(&json!({
                "model": cfg.model,
                "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}],
            }));
            if !key.is_empty() {
                req = req.bearer_auth(key);
            }
            let r = req.send().await?;
            let ok = r.status().is_success();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            if !ok {
                bail!(
                    "the AI said: {}",
                    v["error"]["message"].as_str().unwrap_or("error")
                );
            }
            let host = cfg
                .endpoint
                .split('/')
                .nth(2)
                .unwrap_or("local")
                .to_string();
            Ok((
                v["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                Usage {
                    vendor: host,
                    model: cfg.model.clone(),
                    input: v["usage"]["prompt_tokens"].as_i64().unwrap_or(0),
                    output: v["usage"]["completion_tokens"].as_i64().unwrap_or(0),
                },
            ))
        }
        _ => bail!("no AI is set"),
    }
}

impl crate::Server {
    /// Apply an event signed by the server's own agent account.
    fn apply_as_bot(&self, space: &str, op: Op) -> Result<()> {
        let ev = Event::new(space, &self.bot.account, &self.bot.key.public().id(), op)
            .sign(&self.bot.key);
        self.with_store(|s| s.host_apply(&ev).map(|_| ()))?;
        self.notify();
        Ok(())
    }

    /// Offer (or withdraw) the server as a node in the spaces @furnace is in.
    fn offer(&self, cfg: &AiConfig, name: &str) -> Result<()> {
        let device = self.bot.key.public().id();
        let spaces: Vec<(String, Option<bool>)> = self.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT m.space, n.accepting FROM members m
                 LEFT JOIN nodes n ON n.space = m.space AND n.device = ?2 WHERE m.account = ?1",
            )?;
            let rows = q
                .query_map(rusqlite::params![self.bot.account, device], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })?;
        for (space, accepting) in spaces {
            let want = cfg.enabled();
            if accepting != Some(want) && (want || accepting.is_some()) {
                let op = Op::NodeSet {
                    name: name.to_string(),
                    runners: vec![cfg.runner().into()],
                    accepting: want,
                };
                if let Err(e) = self.apply_as_bot(&space, op) {
                    eprintln!("ai: couldn't offer the server in {space}: {e:#}");
                }
            }
        }
        Ok(())
    }

    async fn take_runs(self: &Shared, cfg: &AiConfig) -> Result<()> {
        if !cfg.enabled() {
            return Ok(());
        }
        let device = self.bot.key.public().id();
        let runs = self.with_store(|s| s.runs_on_node(&device))?;
        for run in runs.into_iter().filter(|r| r.state == "queued") {
            let space = self.with_store(|s| {
                s.conn()
                    .query_row("SELECT space FROM posts WHERE id = ?1", [&run.post], |r| {
                        r.get::<_, String>(0)
                    })
                    .context("no post")
            })?;
            let set = |state: RunState, summary: &str, result: Option<String>| Op::RunSet {
                run: run.id.clone(),
                post: run.post.clone(),
                request_comment: None,
                agent: run.agent.id.clone(),
                state,
                steps: vec![],
                summary: Some(summary.to_string()),
                result_comment: result,
                node: None,
            };
            self.apply_as_bot(
                &space,
                set(RunState::Running, "Working on it on the server", None),
            )?;
            // Status reactions on the ask: 👀 picked up, then ✅ or ❌.
            let target = run
                .request_comment
                .clone()
                .unwrap_or_else(|| run.post.clone());
            let react = |emoji: &str, on: bool| Op::React {
                target: target.clone(),
                emoji: emoji.into(),
                on,
            };
            let _ = self.apply_as_bot(&space, react("👀", true));
            let detail =
                self.with_store(|s| s.tree(&self.bot.account, &run.post, None, Some(64)))?;
            let mut prompt = format!(
                "# {}\n{}:\n{}\n",
                detail.card.title, detail.card.author.name, detail.body
            );
            for c in &detail.comments {
                prompt.push_str(&format!("\n---\n{}:\n{}\n", c.author.name, c.body));
            }
            let memory = self.with_store(|s| Ok(crate::notebook(self, s).digest(8000)))?;
            if !memory.trim().is_empty() {
                prompt = format!("# Team memory\n{memory}\n\n{prompt}");
            }
            let key = self
                .with_store(|s| s.meta_get("ai_key"))?
                .unwrap_or_default();
            let system = format!(
                "You are {}, an apprentice on a team using Blastfurnace. Reply to the thread helpfully and briefly, in Markdown.",
                run.agent.name
            );
            // Nothing secret goes to the provider, and nothing secret comes back into the thread.
            let prompt = self.with_store(|s| Ok(crate::guard::outbound(s, &prompt)))?;
            let answer = complete(cfg, &key, &system, &prompt).await;
            if let Ok((_, u)) = &answer {
                let _ = self.with_store(|s| {
                    crate::spend::record_ai(
                        s,
                        &run.requested_by.id,
                        &space,
                        &u.vendor,
                        &u.model,
                        u.input,
                        u.output,
                    )
                });
            }
            // What was sent and what came back, in the encrypted log.
            if let Some(dir) = &self.config.data_dir {
                let rec = vec![
                    serde_json::json!({"kind": "ai", "run": run.id, "post": run.post, "space": space, "requested_by": run.requested_by.handle, "at": blastfurnace_proto::now_ms()}),
                    serde_json::json!({"kind": "system", "text": system}),
                    serde_json::json!({"kind": "prompt", "text": prompt}),
                    match &answer {
                        Ok((a, u)) => {
                            serde_json::json!({"kind": "answer", "text": a, "model": u.model, "tokens_in": u.input, "tokens_out": u.output})
                        }
                        Err(e) => serde_json::json!({"kind": "error", "text": format!("{e:#}")}),
                    },
                ];
                if let Err(e) =
                    self.with_store(|s| crate::logs::write(dir, s, &self.bot.key, "ai", &rec))
                {
                    eprintln!("ai: couldn't log the call: {e:#}");
                }
            }
            let answer = answer.map(|(a, _)| {
                self.with_store(|s| Ok(crate::guard::outbound(s, &a)))
                    .unwrap_or_default()
            });
            match answer {
                Ok(answer) => {
                    let comment = new_id("c");
                    self.apply_as_bot(
                        &space,
                        Op::CommentCreate {
                            comment: comment.clone(),
                            post: run.post.clone(),
                            parent: run.request_comment.clone(),
                            body: if answer.trim().is_empty() {
                                "(no answer)".into()
                            } else {
                                answer
                            },
                            anchor: None,
                            comment_kind: Default::default(),
                            card: None,
                        },
                    )?;
                    self.apply_as_bot(&space, set(RunState::Done, "Done", Some(comment)))?;
                    let _ = self.apply_as_bot(&space, react("👀", false));
                    let _ = self.apply_as_bot(&space, react("✅", true));
                }
                Err(e) => {
                    self.apply_as_bot(&space, set(RunState::Failed, &format!("{e:#}"), None))?;
                    let _ = self.apply_as_bot(&space, react("👀", false));
                    let _ = self.apply_as_bot(&space, react("❌", true));
                }
            }
        }
        Ok(())
    }
}

/// Keep the server's node offer current and answer runs placed on it.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.seq.subscribe();
        loop {
            let cfg = srv.with_store(|s| get(s)).unwrap_or_default();
            let name = format!("{} (server)", srv.config.name);
            // Re-offer when the setting changes or someone joins @furnace to a space.
            let s2 = srv.clone();
            let c2 = cfg.clone();
            let _ = tokio::task::spawn_blocking(move || s2.offer(&c2, &name)).await;
            if let Err(e) = srv.take_runs(&cfg).await {
                eprintln!("ai: {e:#}");
            }
            if let Some(dir) = &srv.config.data_dir {
                let keep = srv
                    .with_store(|s| Ok(crate::logs::retention_days(s)))
                    .unwrap_or(90);
                let _ = crate::logs::wipe(dir, keep);
            }
            // The Scribe writes up finished jobs whatever the AI setting.
            let s3 = srv.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || {
                s3.with_store(|s| crate::library::scribe(&s3, s))
            })
            .await
            {
                eprintln!("scribe: {e:#}");
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}
