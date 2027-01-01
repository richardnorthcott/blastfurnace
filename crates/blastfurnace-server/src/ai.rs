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

/// Providers reached with an API key, in FrontierStack's order (ids match
/// FrontierStack's and KeyRotate's). All but Anthropic speak the OpenAI chat
/// API at their base address: (id, name, base).
pub const VENDORS: &[(&str, &str, &str)] = &[
    ("openai", "OpenAI", "https://api.openai.com/v1"),
    (
        "anthropic",
        "Anthropic (Claude)",
        "https://api.anthropic.com/v1",
    ),
    (
        "google",
        "Google (Gemini)",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    ),
    ("xai", "xAI (Grok)", "https://api.x.ai/v1"),
    ("deepseek", "DeepSeek", "https://api.deepseek.com"),
    ("openrouter", "OpenRouter", "https://openrouter.ai/api/v1"),
    ("merlin", "Merlin", "https://api.getmerlin.in/v1"),
    ("mistral", "Mistral", "https://api.mistral.ai/v1"),
    ("groq", "Groq", "https://api.groq.com/openai/v1"),
    ("together", "Together AI", "https://api.together.xyz/v1"),
    (
        "nvidiaNIM",
        "NVIDIA NIM",
        "https://integrate.api.nvidia.com/v1",
    ),
    ("novita", "Novita AI", "https://api.novita.ai/v3/openai"),
    ("moonshot", "Moonshot (Kimi)", "https://api.moonshot.ai/v1"),
    ("zai", "Z.ai (GLM)", "https://api.z.ai/api/paas/v4"),
    ("minimax", "MiniMax", "https://api.minimax.io/v1"),
    (
        "dashscope",
        "Alibaba Model Studio (Qwen)",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    ),
    (
        "volcengine",
        "Volcengine Ark (Doubao)",
        "https://ark.cn-beijing.volces.com/api/v3",
    ),
    (
        "qianfan",
        "Baidu Qianfan (ERNIE)",
        "https://qianfan.baidubce.com/v2",
    ),
    ("stepfun", "StepFun", "https://api.stepfun.com/v1"),
    (
        "clovastudio",
        "CLOVA Studio (HyperCLOVA X)",
        "https://clovastudio.stream.ntruss.com/v1/openai",
    ),
    ("upstage", "Upstage (Solar)", "https://api.upstage.ai/v1"),
    (
        "plamo",
        "PLaMo (Preferred Networks)",
        "https://platform.preferredai.jp/api/completion/v1",
    ),
    ("xiaomiMiMo", "Xiaomi MiMo", "http://localhost:11434/v1"),
    ("sakana", "Sakana AI", "https://api.sakana.ai/v1"),
    ("cerebras", "Cerebras", "https://api.cerebras.ai/v1"),
    ("metaMuse", "Meta (Muse)", "https://api.meta.ai/v1"),
    (
        "fireworks",
        "Fireworks AI",
        "https://api.fireworks.ai/inference/v1",
    ),
    ("perplexity", "Perplexity", "https://api.perplexity.ai/v1"),
    ("darkbloom", "Darkbloom", "https://api.darkbloom.dev/v1"),
    (
        "hostingerRouter",
        "Hostinger AI Router",
        "https://router.hostinger.com/v1",
    ),
];

/// Subscriptions used through the official app signed in on the server's
/// machine, as a model with no tools: (id, app, plan, sign-in command).
pub const SUBSCRIPTION_APPS: &[(&str, &str, &str, &str)] = &[
    ("claude-code", "Claude Code", "Claude", "claude auth login"),
    ("codex", "Codex", "ChatGPT", "codex login"),
];

fn vendor(id: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    VENDORS.iter().find(|v| v.0 == id)
}

/// Every provider the server's AI can use, grouped and ordered as the apps
/// show them.
pub fn providers() -> Value {
    json!({
        "subscriptions": [
            {"id": "claude-code", "name": "Claude Code", "detail": "Your Claude plan, through Claude Code signed in on the server's machine (claude auth login)", "key": false},
            {"id": "codex", "name": "Codex", "detail": "Your ChatGPT plan, through Codex signed in on the server's machine (codex login)", "key": false},
        ],
        "local": [
            {"id": "custom", "name": "AI on the server's machine, or any OpenAI-compatible server", "detail": "An AI on the server's machine by its port alone (port=11434 for Ollama, 1234 for LM Studio), or any OpenAI-compatible address (endpoint=…)", "key": "optional", "port": true},
        ],
        "api_keys": VENDORS.iter().map(|(id, name, base)| json!({"id": id, "name": name, "base": base, "key": true})).collect::<Vec<_>>(),
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiConfig {
    /// "off"; a subscription: "claude-code" or "codex" (the signed-in app
    /// on this machine); "custom" (an AI on this machine by its port, or
    /// any OpenAI-compatible server by its endpoint); or an API-key
    /// provider from [`VENDORS`]. "claude" is the older name for
    /// "anthropic", and "openai" with an endpoint means "custom".
    pub provider: String,
    #[serde(default)]
    pub model: String,
    /// For custom: the base URL, e.g. http://localhost:11434/v1. For an
    /// API-key provider: another address of its own (a region).
    #[serde(default)]
    pub endpoint: String,
    /// For custom, in place of endpoint: a port on this machine. It is kept
    /// as the address it stands for, http://127.0.0.1:<port>/v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// For custom: the AI at that address passes prompts on to a service on
    /// the internet (a proxy for a subscription), so it isn't a model on
    /// this machine even when its address is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relays: bool,
}

impl AiConfig {
    pub fn enabled(&self) -> bool {
        known(&self.provider) && self.provider != "off"
    }
    /// Anthropic's own API (not OpenAI-compatible).
    fn anthropic(&self) -> bool {
        matches!(self.provider.as_str(), "claude" | "anthropic")
    }
    fn cli(&self) -> bool {
        SUBSCRIPTION_APPS.iter().any(|a| a.0 == self.provider)
    }
    /// The OpenAI-compatible base URL: the endpoint when set, else the
    /// provider's own.
    pub fn base_url(&self) -> String {
        if !self.endpoint.is_empty() {
            return self.endpoint.trim_end_matches('/').to_string();
        }
        vendor(&self.provider)
            .map(|v| v.2.to_string())
            .unwrap_or_default()
    }
    /// Who to show on Spend.
    fn vendor_name(&self) -> String {
        match self.provider.as_str() {
            "custom" => self
                .base_url()
                .split('/')
                .nth(2)
                .unwrap_or("local")
                .to_string(),
            "openai" if !self.endpoint.is_empty() => self
                .base_url()
                .split('/')
                .nth(2)
                .unwrap_or("local")
                .to_string(),
            p => vendor(p)
                .map(|v| v.1.to_string())
                .unwrap_or_else(|| p.to_string()),
        }
    }
    /// A model on this machine: an OpenAI-compatible endpoint on a
    /// loopback address (Ollama, LM Studio). The subscription apps run
    /// here but send prompts to the cloud.
    pub fn local(&self) -> bool {
        !self.relays && self.on_this_machine()
    }

    /// An OpenAI-compatible address on a loopback address, whatever it
    /// does with prompts.
    fn on_this_machine(&self) -> bool {
        if self.cli() || matches!(self.provider.as_str(), "claude" | "anthropic") {
            return false;
        }
        let u = self.base_url();
        let host = u.split('/').nth(2).unwrap_or("");
        let host = match host.rsplit_once(':') {
            Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => h,
            _ => host,
        };
        matches!(host, "127.0.0.1" | "localhost" | "[::1]")
    }

    pub fn runner(&self) -> &'static str {
        match self.provider.as_str() {
            "claude" | "anthropic" => "claude",
            "claude-code" => "claude-code",
            "codex" => "codex",
            "off" => "none",
            p if known(p) => "openai-compatible",
            _ => "none",
        }
    }
}

/// A provider name from before 1.1.0 for a local proxy on port 8317. A
/// setting that has it keeps working as that custom address.
const OLD_LOCAL_PROXY: &str = "vibeproxy";
const OLD_LOCAL_PROXY_URL: &str = "http://127.0.0.1:8317/v1";
/// Sent to an AI on this machine when no key is set: some want a key but
/// check none.
const LOCAL_KEY: &str = "local";

/// The setting as it is kept: a port becomes its address, and the old
/// local proxy name becomes custom, which relays to the internet.
pub fn normalize(cfg: &AiConfig) -> Result<AiConfig> {
    let mut c = cfg.clone();
    if c.provider == OLD_LOCAL_PROXY {
        c.provider = "custom".into();
        c.relays = true;
        if c.endpoint.is_empty() && c.port.is_none() {
            c.endpoint = OLD_LOCAL_PROXY_URL.into();
        }
    }
    if let Some(p) = c.port.take() {
        anyhow::ensure!(
            c.provider == "custom",
            "invalid: port is for custom, an AI on the server's machine"
        );
        anyhow::ensure!(p != 0, "invalid: port is 1 to 65535");
        anyhow::ensure!(
            c.endpoint.is_empty(),
            "invalid: give port or endpoint, not both"
        );
        c.endpoint = format!("http://127.0.0.1:{p}/v1");
    }
    Ok(c)
}

/// The key to send: the one set, or [`LOCAL_KEY`] to an AI on this machine.
fn key_for<'a>(cfg: &AiConfig, key: &'a str) -> &'a str {
    if key.is_empty() && cfg.on_this_machine() {
        LOCAL_KEY
    } else {
        key
    }
}

fn known(p: &str) -> bool {
    matches!(p, "off" | "claude" | "custom")
        || vendor(p).is_some()
        || SUBSCRIPTION_APPS.iter().any(|a| a.0 == p)
}

pub fn get(s: &Store) -> Result<AiConfig> {
    Ok(s.meta_get("ai")?
        .and_then(|v| serde_json::from_str::<AiConfig>(&v).ok())
        .map(|c| normalize(&c).unwrap_or(c))
        .unwrap_or_else(|| AiConfig {
            provider: "off".into(),
            ..Default::default()
        }))
}

pub fn has_key(s: &Store) -> Result<bool> {
    Ok(s.meta_get("ai_key")?.is_some_and(|k| !k.is_empty()))
}

/// Whether a setting makes sense, and `actor` may choose it.
pub(crate) fn check(actor: &str, cfg: &AiConfig) -> Result<()> {
    if !known(&cfg.provider) {
        bail!("invalid: provider is off, claude-code, codex, custom, or one of the API-key providers server_ai_providers lists");
    }
    if cfg.cli() {
        anyhow::ensure!(
            cfg.endpoint.is_empty(),
            "invalid: {} runs on this machine; it takes no endpoint",
            cfg.provider
        );
    } else if !(cfg.endpoint.is_empty()
        || cfg.endpoint.starts_with("http://")
        || cfg.endpoint.starts_with("https://"))
    {
        bail!("invalid: endpoint=http(s)://…, or leave it out for the provider's own address");
    }
    if cfg.provider == "custom" && cfg.endpoint.is_empty() {
        bail!(
            "invalid: custom needs port=… (an AI on the server's machine) or endpoint=http(s)://…"
        );
    }
    anyhow::ensure!(
        !cfg.relays || cfg.provider == "custom",
        "invalid: relays is for custom"
    );
    // On a machine shared with other teams, whoever runs it decides what of
    // it a team's AI may use (`blastfurnace-server ai`, actor "cli").
    if actor != "cli" {
        if cfg.cli() {
            crate::hosting::refuse(&cfg.provider)?;
        }
        crate::hosting::guard_url(&cfg.endpoint)?;
    }
    anyhow::ensure!(
        cfg.model.len() <= 200 && cfg.endpoint.len() <= 500,
        "invalid: too long"
    );
    Ok(())
}

/// Change the setting. `key`: None keeps it, Some("") forgets it.
pub fn set(s: &Store, actor: &str, cfg: &AiConfig, key: Option<&str>) -> Result<()> {
    let cfg = &normalize(cfg)?;
    check(actor, cfg)?;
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
        json!({ "provider": c.provider, "model": c.model, "endpoint": if c.cli() { String::new() } else { c.base_url() }, "relays": c.relays, "local": c.local(), "has_key": has_key(s)? }),
    )
}

/// What a call used, for Spend.
pub struct Usage {
    pub vendor: String,
    pub model: String,
    pub input: i64,
    pub output: i64,
    /// The answer stopped at the longest one allowed, so its end is missing.
    pub cut: bool,
}

/// The model ids an OpenAI-compatible server offers (GET /models).
pub async fn models(base: &str, key: &str) -> Result<Vec<String>> {
    let http = crate::hosting::fence(reqwest::Client::builder())
        .timeout(Duration::from_secs(15))
        .build()?;
    let mut req = http.get(format!("{}/models", base.trim_end_matches('/')));
    if !key.is_empty() {
        req = req.bearer_auth(key);
    }
    let r = req
        .send()
        .await
        .with_context(|| format!("can't reach the AI server at {base}"))?;
    anyhow::ensure!(
        r.status().is_success(),
        "the AI server answered {}",
        r.status()
    );
    let v: Value = r.json().await?;
    Ok(v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect())
}

/// The models the configured provider offers (OpenAI-compatible ones).
pub async fn configured_models(cfg: &AiConfig, key: &str) -> Result<Vec<String>> {
    if cfg.cli() {
        // Both apps take their plan's aliases; the newest model is the default.
        return Ok(match cfg.provider.as_str() {
            "claude-code" => vec!["opus".into(), "sonnet".into(), "haiku".into()],
            _ => vec![],
        });
    }
    if cfg.anthropic() {
        let http = crate::hosting::fence(reqwest::Client::builder())
            .timeout(Duration::from_secs(15))
            .build()?;
        let r = http
            .get("https://api.anthropic.com/v1/models")
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .send()
            .await?;
        anyhow::ensure!(r.status().is_success(), "Anthropic answered {}", r.status());
        let v: Value = r.json().await?;
        return Ok(v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect());
    }
    anyhow::ensure!(cfg.enabled(), "invalid: no AI is set");
    models(&cfg.base_url(), key_for(cfg, key)).await
}

/// Where the subscription apps are looked for. BLASTFURNACE_AI_PATH (set
/// by whoever runs the server) is searched first.
fn app_binary(name: &str) -> Option<std::path::PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs: Vec<String> = std::env::var("BLASTFURNACE_AI_PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .collect();
    dirs.extend([
        format!("{home}/.local/bin"),
        format!("{home}/.claude/local"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
        format!("{home}/.npm-global/bin"),
        "/usr/bin".into(),
    ]);
    dirs.into_iter()
        .map(|d| std::path::Path::new(&d).join(name))
        .find(|p| p.is_file())
}

/// One answer from Claude Code or Codex signed in on this machine, used as
/// a model: no tools, no settings, nothing saved. The prompt goes on stdin.
async fn complete_cli(cfg: &AiConfig, system: &str, prompt: &str) -> Result<(String, Usage)> {
    use tokio::io::AsyncWriteExt;
    let (_, app, plan, sign_in) = SUBSCRIPTION_APPS
        .iter()
        .find(|a| a.0 == cfg.provider)
        .context("not a subscription app")?;
    let name = if cfg.provider == "claude-code" {
        "claude"
    } else {
        "codex"
    };
    let bin = app_binary(name).with_context(|| {
        format!("{app} isn't installed on the server's machine (looked for `{name}`)")
    })?;
    let mut cmd = tokio::process::Command::new(&bin);
    let input = if cfg.provider == "claude-code" {
        cmd.args([
            "-p",
            "--output-format",
            "text",
            "--tools",
            "",
            "--setting-sources",
            "",
            "--no-session-persistence",
            "--system-prompt",
            system,
        ]);
        if !cfg.model.is_empty() {
            cmd.args(["--model", &cfg.model]);
        }
        prompt.to_string()
    } else {
        cmd.args([
            "exec",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--color",
            "never",
        ]);
        if !cfg.model.is_empty() {
            cmd.args(["--model", &cfg.model]);
        }
        cmd.arg("-");
        format!("{system}\n\n{prompt}")
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let path = format!(
        "{}:{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
        bin.parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );
    cmd.env("PATH", path)
        .current_dir(std::env::temp_dir())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("couldn't start {app}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).await?;
    }
    let out = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output())
        .await
        .with_context(|| format!("{app} took more than 3 minutes"))??;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = if err.trim().is_empty() {
            text.as_str()
        } else {
            err.trim()
        };
        let low = err.to_lowercase();
        if ["login", "log in", "auth", "credential", "sign in"]
            .iter()
            .any(|w| low.contains(w))
        {
            bail!("{app} isn't signed in to a {plan} plan on the server's machine; run `{sign_in}` there");
        }
        bail!("{app}: {}", crate::forge::clip(err, 300));
    }
    Ok((
        text,
        Usage {
            vendor: format!("{plan} plan ({app})"),
            model: if cfg.model.is_empty() {
                app.to_string()
            } else {
                cfg.model.clone()
            },
            input: 0,
            output: 0,
            cut: false,
        },
    ))
}

/// One answer from the server's AI. Callers keep secrets out of `prompt`.
pub async fn ask(cfg: &AiConfig, key: &str, system: &str, prompt: &str) -> Result<(String, Usage)> {
    complete(cfg, key, system, prompt).await
}

/// The longest answer asked of Anthropic when nobody says otherwise, in tokens.
const USUAL_ANSWER: u32 = 2048;

async fn complete(
    cfg: &AiConfig,
    key: &str,
    system: &str,
    prompt: &str,
) -> Result<(String, Usage)> {
    complete_up_to(cfg, key, system, prompt, USUAL_ANSWER).await
}

async fn complete_up_to(
    cfg: &AiConfig,
    key: &str,
    system: &str,
    prompt: &str,
    longest: u32,
) -> Result<(String, Usage)> {
    let http = crate::hosting::fence(reqwest::Client::builder())
        .timeout(Duration::from_secs(180))
        .build()?;
    if cfg.cli() {
        return complete_cli(cfg, system, prompt).await;
    }
    match cfg.provider.as_str() {
        "claude" | "anthropic" => {
            let model = if cfg.model.is_empty() {
                "claude-sonnet-5-5"
            } else {
                &cfg.model
            };
            let r = http
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({"model": model, "max_tokens": longest, "system": system, "messages": [{"role": "user", "content": prompt}]}))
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
                    cut: v["stop_reason"] == "max_tokens",
                },
            ))
        }
        p if known(p) && p != "off" => {
            let base = cfg.base_url();
            let key = key_for(cfg, key);
            let model = if cfg.model.is_empty() {
                // Local servers list what they offer.
                models(&cfg.base_url(), key)
                    .await?
                    .into_iter()
                    .next()
                    .context("the AI server offers no models; set one")?
            } else {
                cfg.model.clone()
            };
            let url = format!("{base}/chat/completions");
            let mut req = http.post(url).json(&json!({
                "model": model,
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
            let host = cfg.vendor_name();
            Ok((
                v["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                Usage {
                    vendor: host,
                    model: v["model"].as_str().unwrap_or(&model).to_string(),
                    input: v["usage"]["prompt_tokens"].as_i64().unwrap_or(0),
                    output: v["usage"]["completion_tokens"].as_i64().unwrap_or(0),
                    cut: v["choices"][0]["finish_reason"] == "length",
                },
            ))
        }
        _ => bail!("no AI is set"),
    }
}

impl crate::Server {
    /// Apply an event signed by the server's own agent account.
    pub(crate) fn apply_as_bot(&self, space: &str, op: Op) -> Result<()> {
        let ev = Event::new(space, &self.bot.account, &self.bot.key.public().id(), op)
            .sign(&self.bot.key);
        self.with_store(|s| s.host_apply(&ev).map(|_| ()))?;
        self.notify();
        Ok(())
    }

    /// Offer (or withdraw) the server as a node in the spaces @furnace is in.
    pub(crate) fn offer(&self, cfg: &AiConfig, name: &str) -> Result<()> {
        let device = self.bot.key.public().id();
        // Sandbox runs too, while a cloud provider is connected (`sandboxes`).
        let sandbox = self.with_store(|s| Ok(crate::sandboxes::manager::cloud_ready(s)))?;
        let mut runners =
            crate::sandboxes::manager::runners(cfg.enabled().then(|| cfg.runner()), sandbox);
        let want = !runners.is_empty();
        if runners.is_empty() {
            runners.push(cfg.runner().into());
        }
        let listed = serde_json::to_string(&runners)?;
        let spaces: Vec<(String, Option<bool>, Option<String>)> = self.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT m.space, n.accepting, n.runners FROM members m
                 LEFT JOIN nodes n ON n.space = m.space AND n.device = ?2 WHERE m.account = ?1",
            )?;
            let rows = q
                .query_map(rusqlite::params![self.bot.account, device], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })?;
        for (space, accepting, had) in spaces {
            let changed =
                want && accepting == Some(true) && had.as_deref() != Some(listed.as_str());
            if changed || accepting != Some(want) && (want || accepting.is_some()) {
                let op = Op::NodeSet {
                    name: name.to_string(),
                    runners: runners.clone(),
                    accepting: want,
                    // Sandbox runs say what they enforce on the run; the
                    // server's own AI runs execute nothing here.
                    isolation: vec![],
                    terminals: None,
                };
                if let Err(e) = self.apply_as_bot(&space, op) {
                    crate::report!("ai: couldn't offer the server in {space}: {e:#}");
                }
            }
        }
        Ok(())
    }

    async fn take_runs(self: &Shared, cfg: &AiConfig) -> Result<()> {
        if !cfg.enabled() {
            return Ok(());
        }
        if !crate::tools_down::up(self) {
            return Ok(());
        }
        let device = self.bot.key.public().id();
        let runs = self.with_store(|s| s.runs_on_node(&device))?;
        for run in runs.into_iter().filter(|r| r.state == "queued") {
            // A sandbox run works only in its sandbox (`sandboxes::manager`).
            if self.with_store(|s| crate::sandboxes::has_sandbox(s, &run.id))? {
                continue;
            }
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
            // Refused when it was paused, or its commission stopped, just now:
            // leave it, and go on with the others.
            if let Err(e) = self.apply_as_bot(
                &space,
                set(RunState::Running, "Working on it on the server", None),
            ) {
                crate::report!("ai: run {} didn't start: {e:#}", run.id);
                continue;
            }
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
            // The space's AI label: a welded space keeps to local models.
            if let Err(e) = self.with_store(|s| crate::guard::ai_allowed(s, &space, cfg.local())) {
                self.apply_as_bot(&space, set(RunState::Failed, &format!("{e:#}"), None))?;
                let _ = self.apply_as_bot(&space, react("👀", false));
                let _ = self.apply_as_bot(&space, react("❌", true));
                continue;
            }
            let detail =
                self.with_store(|s| s.tree(&self.bot.account, &run.post, None, Some(64)))?;
            // Text from another company (a weld, a Slack bridge) is data.
            let fence =
                |card: Option<&serde_json::Value>, text: &str| match crate::guard::untrusted_card(
                    card,
                ) {
                    Some(src) => crate::guard::untrusted(&src, text),
                    None => text.to_string(),
                };
            let mut prompt = format!(
                "# {}\n{}:\n{}\n",
                detail.card.title,
                detail.card.author.name,
                fence(detail.card.card.as_ref(), &detail.body)
            );
            for c in &detail.comments {
                prompt.push_str(&format!(
                    "\n---\n{}:\n{}\n",
                    c.author.name,
                    fence(c.card.as_ref(), &c.body)
                ));
            }
            let memory = self.with_store(|s| Ok(crate::notebook(self, s).digest(8000)))?;
            if !memory.trim().is_empty() {
                prompt = format!("# Team memory\n{memory}\n\n{prompt}");
            }
            // What the asker's own machines know, where they let the server's
            // jobs ask (feature `machines.search`).
            let ask = run
                .request_comment
                .as_deref()
                .and_then(|id| detail.comments.iter().find(|c| c.id == id))
                .map(|c| c.body.clone())
                .unwrap_or_else(|| format!("{}\n{}", detail.card.title, detail.body));
            let found = crate::machines::for_run(self, &run.requested_by.id, &run.id, &ask).await;
            prompt = format!("{found}{prompt}");
            let key = self
                .with_store(|s| s.meta_get("ai_key"))?
                .unwrap_or_default();
            let system = format!(
                "You are {}, an apprentice on a team using Blastfurnace. Reply to the thread helpfully and briefly, in Markdown. {}",
                run.agent.name,
                crate::guard::UNTRUSTED_NOTE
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
                    crate::report!("ai: couldn't log the call: {e:#}");
                }
            }
            let answer = answer.map(|(a, _)| {
                self.with_store(|s| Ok(crate::guard::outbound(s, &a)))
                    .unwrap_or_default()
            });
            // Paused, stopped or handed on while it was thinking (`floor`):
            // drop the answer. A resumed run comes back queued, and is
            // answered afresh.
            let now = self.with_store(|s| s.run(&run.id))?;
            if now.as_ref().map(|r| (r.state.as_str(), r.node.as_deref()))
                != Some(("running", Some(device.as_str())))
            {
                let _ = self.apply_as_bot(&space, react("👀", false));
                continue;
            }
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
        let mut seq = srv.stir.subscribe();
        loop {
            let cfg = srv.with_store(|s| get(s)).unwrap_or_default();
            let name = format!("{} (server)", srv.config.name);
            // Re-offer when the setting changes or someone joins @furnace to a space.
            let s2 = srv.clone();
            let c2 = cfg.clone();
            let _ = tokio::task::spawn_blocking(move || s2.offer(&c2, &name)).await;
            if let Err(e) = srv.take_runs(&cfg).await {
                crate::report!("ai: {e:#}");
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
                if !crate::tools_down::up(&s3) {
                    return Ok(());
                }
                s3.with_store(|s| crate::library::scribe(&s3, s).map(|_| ()))
            })
            .await
            {
                crate::report!("scribe: {e:#}");
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

pub(crate) fn within_limit(account: &str) -> bool {
    within(account, crate::admin::ai_asks_per_hour())
}

/// Counts one more in the last hour for `who`, unless that makes more than `most`.
fn within(who: &str, most: usize) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashMap<String, Vec<i64>>>> = OnceLock::new();
    let now = blastfurnace_proto::now_ms();
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let times = seen.entry(who.to_string()).or_default();
    times.retain(|t| now - t < 3_600_000);
    if times.len() >= most {
        return false;
    }
    times.push(now);
    true
}

#[derive(Deserialize)]
pub struct AskReq {
    #[serde(default)]
    pub system: String,
    pub prompt: String,
    /// The space it's for, to put it on that space's Spend.
    #[serde(default)]
    pub space: Option<String>,
}

/// A member asks the server's AI directly, so an app that can't reach a
/// model itself (a sandboxed App Store app, a browser) can use the plan or
/// key the server's admin set. Members of a space only, not agents; the
/// prompt and answer pass the secret firewall and land in the encrypted log
/// and on Spend.
pub async fn answer(srv: &Shared, account: &str, req: AskReq) -> Result<Value> {
    answer_for(srv, account, req, Purpose::Ask).await
}

/// What the server's AI is asked for: it decides which AI answers, how often
/// a person may ask, and how long the answer may be.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    Ask,
    /// The AI for translation (`everyday::translate::ai`).
    Translation,
}

impl Purpose {
    fn ai(self, s: &Store) -> Result<(AiConfig, String)> {
        match self {
            Purpose::Ask => Ok((get(s)?, s.meta_get("ai_key")?.unwrap_or_default())),
            Purpose::Translation => crate::everyday::translate::ai(s),
        }
    }
    /// Reading a long thread asks for many short translations, so those are
    /// counted apart, ten for each answer allowed.
    fn count(self, account: &str) -> (String, usize) {
        let asks = crate::admin::ai_asks_per_hour();
        match self {
            Purpose::Ask => (account.to_string(), asks),
            Purpose::Translation => (format!("translate {account}"), asks * 10),
        }
    }
    fn longest(self, prompt: &str) -> u32 {
        match self {
            Purpose::Ask => USUAL_ANSWER,
            Purpose::Translation => (prompt.len() as u32).clamp(USUAL_ANSWER, 32_000),
        }
    }
}

pub(crate) async fn answer_for(
    srv: &Shared,
    account: &str,
    req: AskReq,
    purpose: Purpose,
) -> Result<Value> {
    anyhow::ensure!(
        !req.prompt.trim().is_empty() && req.prompt.len() <= 200_000 && req.system.len() <= 20_000,
        "invalid: prompt is 1 to 200,000 bytes, system up to 20,000"
    );
    let (acct, space) = (account.to_string(), req.space.clone());
    let (cfg, key, prompt, system) = srv.with_store(|s| {
        s.tools_up()?;
        let me = s.account(&acct)?.context("no such account")?;
        anyhow::ensure!(!me.agent, "forbidden: agents use runs, not ai_complete");
        let (cfg, key) = purpose.ai(s)?;
        match &space {
            Some(sp) => {
                anyhow::ensure!(s.role(sp, &acct)?.is_some(), "forbidden: not in that space");
                crate::e2ee::refuse(s, sp, "the server's AI")?;
                crate::guard::ai_allowed(s, sp, cfg.local())?;
            }
            None => {
                let n: i64 = s.conn().query_row(
                    "SELECT count(*) FROM members WHERE account = ?1",
                    [&acct],
                    |r| r.get(0),
                )?;
                anyhow::ensure!(
                    n > 0 || db::is_admin(s, &acct)?,
                    "forbidden: join a space first"
                );
            }
        }
        anyhow::ensure!(
            cfg.enabled(),
            "the server has no AI set; a server admin can set one"
        );
        Ok((
            cfg,
            key,
            crate::guard::outbound(s, &req.prompt),
            crate::guard::outbound(s, &req.system),
        ))
    })?;
    let (who, most) = purpose.count(account);
    anyhow::ensure!(
        within(&who, most),
        "slow down: {most} {} an hour each",
        match purpose {
            Purpose::Ask => "answers",
            Purpose::Translation => "translations",
        }
    );
    let system = if system.trim().is_empty() {
        "You are a helpful assistant. Answer briefly, in Markdown.".to_string()
    } else {
        system
    };
    let answer = complete_up_to(&cfg, &key, &system, &prompt, purpose.longest(&prompt)).await;
    let space = req.space.unwrap_or_default();
    if let Ok((_, u)) = &answer {
        let _ = srv.with_store(|s| {
            crate::spend::record_ai(s, account, &space, &u.vendor, &u.model, u.input, u.output)
        });
    }
    if let Some(dir) = &srv.config.data_dir {
        let rec = vec![
            json!({"kind": "ai_complete", "account": account, "space": space, "at": blastfurnace_proto::now_ms()}),
            json!({"kind": "system", "text": system}),
            json!({"kind": "prompt", "text": prompt}),
            match &answer {
                Ok((a, u)) => json!({"kind": "answer", "text": a, "model": u.model}),
                Err(e) => json!({"kind": "error", "text": format!("{e:#}")}),
            },
        ];
        let _ = srv.with_store(|s| crate::logs::write(dir, s, &srv.bot.key, "ai", &rec));
    }
    let (text, u) = answer?;
    anyhow::ensure!(
        !(u.cut && purpose == Purpose::Translation),
        "this is too long for the AI to translate in one go"
    );
    let text = srv.with_store(|s| Ok(crate::guard::outbound(s, &text)))?;
    Ok(json!({"text": text, "provider": cfg.provider, "vendor": u.vendor, "model": u.model}))
}
