// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tuyeres: Blastfurnace on the messaging apps people already have open.
//!
//! A tuyere is the nozzle that blows air into a blast furnace; these blow
//! Blastfurnace's nudges, reminders, digests and @mentions out to Telegram,
//! Discord, Matrix, WhatsApp, LINE, SMS (Twilio) and email, and carry the
//! answers back in.
//!
//! - A server admin sets up each channel (`/v1/admin/channels`): its bot
//!   token and other secrets stay in the encrypted database and are never
//!   answered. Each channel has a kill switch, and one for what comes in.
//! - A person links their account on a channel with a one-time code: they
//!   ask for a code, send it to the bot, and the bot's inbound message with
//!   the code links it. They can unlink at any time (or say "stop").
//! - Their delivery preference orders the channels, falls back to the next
//!   one when a send fails, picks what goes out (nudges, reminders, digests,
//!   mentions), and uses their Bellows quiet hours.
//! - The Bellows hands each nudge, reminder and digest here as well as
//!   delivering it in the app; mentions are found in the log.
//! - Each message is a delivery receipt: queued, sent, delivered and read
//!   where the channel says so, or failed with the reason.
//! - A reply to a delivered message becomes a comment on its post, signed
//!   by @furnace with a `channel_message` card naming the person and the
//!   channel; "done", "snooze 2h", "not me" answer the person's own nudge.
//!   Inbound text is untrusted: signatures are checked where the platform
//!   signs, the secret firewall runs over it, and it is rate-limited per
//!   channel and per person. Nothing riskier than a person's own nudge is
//!   approved from a channel.
//!
//! Each channel's file maps its API (`ChannelAdapter`); the queue, links,
//! preferences and inbound handling are here. Delivery goes through a
//! `DeliveryEngine`; Syrup can take that over later.

use crate::{auth, blocking, db, ApiError, ApiResult, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardField, CommentKind, Op};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub mod aws_sms;
pub mod discord;
pub mod email;
pub mod line;
pub mod matrix;
pub mod ntt;
pub mod plivo;
pub mod solapi;
pub mod telegram;
pub mod textsend;
pub mod twilio;
pub mod vonage;
pub mod whatsapp;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_tuyere_adapters(
    kind TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 1,
    inbound INTEGER NOT NULL DEFAULT 1,
    config TEXT NOT NULL DEFAULT '{}',
    secret TEXT NOT NULL DEFAULT '{}',
    hook_key TEXT NOT NULL,
    cursor TEXT,
    error TEXT,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tuyere_identities(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    kind TEXT NOT NULL,
    external TEXT NOT NULL,
    address TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    linked_at INTEGER NOT NULL,
    last_inbound INTEGER,
    UNIQUE(kind, external)
);
CREATE INDEX IF NOT EXISTS srv_tuyere_identities_account ON srv_tuyere_identities(account);
CREATE TABLE IF NOT EXISTS srv_tuyere_codes(
    hash TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    kind TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tuyere_prefs(
    account TEXT PRIMARY KEY,
    json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tuyere_outbox(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    identity TEXT NOT NULL,
    kind TEXT NOT NULL,
    purpose TEXT NOT NULL,
    text TEXT NOT NULL,
    space TEXT,
    post TEXT,
    comment TEXT,
    nudge TEXT,
    reply_token TEXT,
    chain TEXT NOT NULL DEFAULT '[]',
    fallback_from TEXT,
    status TEXT NOT NULL DEFAULT 'queued',
    reason TEXT,
    platform_id TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    not_before INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_tuyere_outbox_due ON srv_tuyere_outbox(status, not_before);
CREATE INDEX IF NOT EXISTS srv_tuyere_outbox_who ON srv_tuyere_outbox(account, created_at);
CREATE INDEX IF NOT EXISTS srv_tuyere_outbox_platform ON srv_tuyere_outbox(kind, platform_id);
CREATE TABLE IF NOT EXISTS srv_sms_spend(
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    month TEXT NOT NULL,
    parts INTEGER NOT NULL,
    yen INTEGER NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_sms_spend_month ON srv_sms_spend(provider, month);
CREATE TABLE IF NOT EXISTS srv_sms_events(
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    events TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL,
    error TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_sms_events_due ON srv_sms_events(next_at);
CREATE TABLE IF NOT EXISTS srv_sms_optouts(
    number TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    word TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tuyere_seen(
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(kind, id)
);
"#;

const AGENT: &str = "Blastfurnace (https://github.com/richardnorthcott/blastfurnace)";
/// How long a link code lasts.
const CODE_TTL: i64 = 15 * 60_000;
/// Sends tried before a message fails over to the next channel.
const ATTEMPTS: i64 = 3;
/// How far back a reply with nothing quoted looks for what it answers.
const CONTEXT_WINDOW: i64 = 3 * 86_400_000;
/// Longest inbound text taken.
const MAX_IN: usize = 4000;

// MARK: kinds and capabilities

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    AwsSms,
    Discord,
    Email,
    Line,
    Matrix,
    NttCpaas,
    Plivo,
    Sms,
    Solapi,
    Telegram,
    Vonage,
    WhatsApp,
}

impl Kind {
    pub const ALL: [Kind; 12] = [
        Kind::AwsSms,
        Kind::Discord,
        Kind::Email,
        Kind::Line,
        Kind::Matrix,
        Kind::NttCpaas,
        Kind::Plivo,
        Kind::Sms,
        Kind::Solapi,
        Kind::Telegram,
        Kind::Vonage,
        Kind::WhatsApp,
    ];

    /// Providers an app's texts can go through, in the order they are
    /// tried when more than one fits a number equally well.
    pub const TEXTS: [Kind; 6] = [
        Kind::Sms,
        Kind::Vonage,
        Kind::Plivo,
        Kind::AwsSms,
        Kind::Solapi,
        Kind::NttCpaas,
    ];

    /// Channels that only carry texts from apps: no webhooks, no links.
    pub fn sends_only(self) -> bool {
        matches!(
            self,
            Kind::AwsSms | Kind::Plivo | Kind::Solapi | Kind::Vonage
        )
    }

    /// The name an app's text says it went by (`provider`).
    pub fn provider(self) -> &'static str {
        match self {
            Kind::Sms => "twilio",
            k => k.id(),
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        let s = s.trim().to_ascii_lowercase();
        let s = match s.as_str() {
            "twilio" => "sms",
            "mail" => "email",
            "ntt" => "ntt_cpaas",
            "aws" | "amazon" | "amazon_sms" => "aws_sms",
            "nexmo" => "vonage",
            other => other,
        };
        Kind::ALL.into_iter().find(|k| k.id() == s)
    }

    pub fn id(self) -> &'static str {
        match self {
            Kind::AwsSms => "aws_sms",
            Kind::Discord => "discord",
            Kind::Email => "email",
            Kind::Line => "line",
            Kind::Matrix => "matrix",
            Kind::NttCpaas => "ntt_cpaas",
            Kind::Plivo => "plivo",
            Kind::Sms => "sms",
            Kind::Solapi => "solapi",
            Kind::Telegram => "telegram",
            Kind::Vonage => "vonage",
            Kind::WhatsApp => "whatsapp",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::AwsSms => "SMS (Amazon, texts from apps)",
            Kind::Discord => "Discord",
            Kind::Email => "Email",
            Kind::Line => "LINE",
            Kind::Matrix => "Matrix",
            Kind::NttCpaas => "SMS (NTT CPaaS, urgent alerts)",
            Kind::Plivo => "SMS (Plivo, texts from apps)",
            Kind::Sms => "SMS",
            Kind::Solapi => "SMS (SOLAPI, Korea, texts from apps)",
            Kind::Telegram => "Telegram",
            Kind::Vonage => "SMS (Vonage, texts from apps)",
            Kind::WhatsApp => "WhatsApp",
        }
    }

    /// Config keys that are secrets: kept, never answered.
    pub fn secret_keys(self) -> &'static [&'static str] {
        match self {
            Kind::Telegram => &["token", "webhook_secret"],
            Kind::Discord => &["bot_token"],
            Kind::Matrix => &["access_token"],
            Kind::WhatsApp => &["access_token", "app_secret", "verify_token"],
            Kind::Line => &["channel_access_token", "channel_secret"],
            Kind::Sms => &["auth_token", "events_secret"],
            Kind::NttCpaas => &["api_key", "webhook_password", "events_secret"],
            Kind::Email => &["send_token", "inbound_secret"],
            Kind::Vonage | Kind::Solapi => &["api_secret"],
            Kind::Plivo => &["auth_token"],
            Kind::AwsSms => &["secret_access_key"],
        }
    }

    /// Config keys that aren't secret.
    pub fn config_keys(self) -> &'static [&'static str] {
        match self {
            Kind::Telegram => &["bot_username"],
            Kind::Discord => &["application_id", "public_key"],
            Kind::Matrix => &["homeserver", "user_id"],
            Kind::WhatsApp => &[
                "phone_number_id",
                "display_phone",
                "api_version",
                "template",
                "template_language",
            ],
            Kind::Line => &["basic_id"],
            Kind::Sms => &[
                "account_sid",
                "from",
                "messaging_service_sid",
                "rcs",
                "api_send",
                "events_url",
                "numbers",
                "countries",
            ],
            Kind::NttCpaas => &[
                "api_host",
                "sender",
                "monthly_cap_yen",
                "yen_per_message",
                "events_url",
                "api_send",
                "countries",
            ],
            Kind::Email => &["send_url", "from", "inbound_address"],
            Kind::Vonage | Kind::Solapi => &[
                "api_key",
                "from",
                "numbers",
                "api_send",
                "countries",
                "opt_out",
            ],
            Kind::Plivo => &[
                "auth_id",
                "from",
                "numbers",
                "api_send",
                "countries",
                "opt_out",
            ],
            Kind::AwsSms => &[
                "access_key_id",
                "region",
                "configuration_set",
                "from",
                "numbers",
                "api_send",
                "countries",
            ],
        }
    }

    /// Secrets the server makes when the admin gives none (shown once).
    fn generated(self) -> &'static [&'static str] {
        match self {
            Kind::Telegram => &["webhook_secret"],
            Kind::WhatsApp => &["verify_token"],
            Kind::Email => &["inbound_secret"],
            Kind::NttCpaas => &["webhook_password"],
            _ => &[],
        }
    }

    /// Secrets a channel can't work without.
    fn required(self) -> &'static [&'static str] {
        match self {
            Kind::Telegram => &["token"],
            Kind::Discord => &["bot_token", "application_id", "public_key"],
            Kind::Matrix => &["access_token", "homeserver"],
            Kind::WhatsApp => &["access_token", "app_secret", "phone_number_id"],
            Kind::Line => &["channel_access_token", "channel_secret"],
            Kind::Sms => &["auth_token", "account_sid"],
            Kind::NttCpaas => &["api_key", "api_host", "sender"],
            Kind::Email => &["send_url", "from"],
            Kind::Vonage | Kind::Solapi => &["api_key", "api_secret", "from"],
            Kind::Plivo => &["auth_id", "auth_token", "from"],
            Kind::AwsSms => &["access_key_id", "secret_access_key", "region"],
        }
    }
}

/// What a channel can do, for apps to show and for delivery to decide.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    /// webhook, interactions (Discord: commands and buttons) or poll.
    pub inbound: &'static str,
    /// How inbound requests are proved to come from the platform.
    pub verified_by: &'static str,
    /// A reply names the message it answers.
    pub threaded_replies: bool,
    /// Done / Snooze buttons on nudges.
    pub buttons: bool,
    /// Receipts beyond "sent" that the platform reports.
    pub receipts: &'static [&'static str],
    /// Longest message, in characters.
    pub max_len: usize,
    /// Free-form messages only this many hours after the person last wrote.
    pub window_hours: Option<u32>,
}

impl Caps {
    fn json(&self) -> Value {
        json!({"inbound": self.inbound, "verified_by": self.verified_by, "threaded_replies": self.threaded_replies,
            "buttons": self.buttons, "receipts": self.receipts, "max_len": self.max_len, "window_hours": self.window_hours})
    }
}

// MARK: the adapter interface

/// An inbound HTTP request to a channel's webhook.
#[derive(Debug, Clone, Default)]
pub struct Hook {
    pub method: String,
    /// The public address the platform called, with its query (Twilio signs it).
    pub url: String,
    /// Lowercased names.
    pub headers: HashMap<String, String>,
    pub query: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Hook {
    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .get(&k.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).context("invalid: that isn't JSON")
    }
}

/// A message from a person on a channel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InMsg {
    /// The platform's id for the person (Telegram user id, phone number…).
    pub user: String,
    /// Where an answer goes (a chat, a room, a phone number).
    pub address: String,
    pub name: String,
    pub text: String,
    /// The platform's id of the message this replies to, if it says.
    pub reply_to: Option<String>,
    /// A button's data, such as `done:ob_…`.
    pub button: Option<String>,
    /// The platform's id for this message (for dropping repeats).
    pub id: String,
    /// LINE: a token to answer with for free.
    pub reply_token: Option<String>,
}

/// A platform's report on a message we sent.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusUpdate {
    pub platform_id: String,
    /// sent, delivered, read or failed.
    pub status: &'static str,
    pub reason: Option<String>,
}

/// An HTTP answer to a webhook.
#[derive(Debug, Clone, PartialEq)]
pub struct Resp {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

impl Resp {
    pub fn json(v: Value) -> Resp {
        Resp {
            status: 200,
            content_type: "application/json",
            body: v.to_string(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Received {
    pub messages: Vec<InMsg>,
    pub statuses: Vec<StatusUpdate>,
    /// An answer that needs no processing (Discord's PING, WhatsApp's challenge).
    pub immediate: Option<Resp>,
    /// Something the adapter wants to answer with (a Telegram callback id).
    pub ack: Option<String>,
}

/// One message going out.
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    /// The outbox id (used as an idempotency key where the platform has one).
    pub id: String,
    pub address: String,
    /// The platform's id for whoever it is for, for checking that nobody
    /// else reads the address.
    pub person: String,
    pub text: String,
    /// (label, data) buttons, for channels that have them.
    pub buttons: Vec<(String, String)>,
    pub reply_token: Option<String>,
    /// WhatsApp: the person wrote in the last 24 hours.
    pub in_window: bool,
    /// Email: a subject.
    pub subject: String,
    /// Twilio RCS: a rich card or carousel content template (its `types`),
    /// from [`twilio::rich_content`].
    pub rich: Option<Value>,
    /// SMS: which of the channel's numbers it leaves from.
    pub from: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Sent {
    pub platform_id: String,
    /// A better address learnt while sending (Discord's DM channel).
    pub address: Option<String>,
}

#[derive(Debug, Default)]
pub struct Polled {
    pub messages: Vec<InMsg>,
    pub statuses: Vec<StatusUpdate>,
    pub cursor: String,
}

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// One messaging platform. Each lives in its own file.
pub trait ChannelAdapter: Send + Sync {
    fn kind(&self) -> Kind;
    fn caps(&self) -> Caps;
    /// Checks a webhook really came from the platform. Errors are refusals.
    fn verify(&self, h: &Hook) -> Result<()>;
    /// Reads a (verified) webhook.
    fn receive(&self, h: &Hook) -> Result<Received>;
    /// The webhook's answer after the messages were handled; `answers` are
    /// for channels that answer inline (Discord).
    fn respond(&self, r: &Received, answers: &[String]) -> Resp {
        let _ = (r, answers);
        Resp::json(json!({}))
    }
    /// Sends one message. Errors starting `retry:` are worth trying again.
    fn send<'a>(&'a self, m: &'a Outgoing) -> Fut<'a, Sent>;
    /// Polling channels (Matrix): what happened since `cursor`.
    fn poll<'a>(&'a self, cursor: Option<&'a str>) -> Fut<'a, Polled> {
        let _ = cursor;
        Box::pin(async { bail!("this channel doesn't poll") })
    }
    /// Checks the credentials and registers the webhook or commands where
    /// the platform allows. Answers config to keep (such as the bot's name).
    fn setup<'a>(&'a self) -> Fut<'a, Value>;
    /// How a person links: what to send, and where.
    fn how_to_link(&self, code: &str) -> String;
}

/// What every adapter is made from.
pub struct Conf {
    pub kind: Kind,
    pub cfg: Value,
    pub sec: Value,
    /// The platform's API address (a stand-in in tests).
    pub base: String,
    /// This channel's webhook address.
    pub webhook_url: String,
    pub h: reqwest::Client,
}

impl Conf {
    pub fn new(kind: Kind, cfg: Value, sec: Value, default_base: &str, webhook_url: &str) -> Conf {
        let base = cfg["base"]
            .as_str()
            .unwrap_or(default_base)
            .trim_end_matches('/')
            .to_string();
        Conf {
            kind,
            cfg,
            sec,
            base,
            webhook_url: webhook_url.to_string(),
            h: crate::hosting::fence(reqwest::Client::builder())
                .timeout(Duration::from_secs(30))
                .user_agent(AGENT)
                .build()
                .unwrap_or_default(),
        }
    }

    pub fn c(&self, k: &str) -> &str {
        self.cfg[k].as_str().unwrap_or("")
    }

    pub fn s(&self, k: &str) -> &str {
        self.sec[k].as_str().unwrap_or("")
    }

    /// Sends a request and reads its answer as JSON, saying plainly what
    /// went wrong. Errors never carry the address (it can hold a token).
    pub async fn send(&self, rb: reqwest::RequestBuilder) -> Result<Value> {
        let name = self.kind.name();
        let r = rb
            .send()
            .await
            .map_err(|e| anyhow!("retry: {name} didn't answer: {}", e.without_url()))?;
        let status = r.status();
        let text = r.text().await.unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        match status.as_u16() {
            200..=299 => Ok(v),
            401 | 403 => bail!(
                "{name} refused ({status}): {}",
                crate::forge::clip(&platform_error(&v, &text), 200)
            ),
            429 | 500..=599 => bail!("retry: {name} answered {status}; trying again later"),
            _ => bail!(
                "{name} answered {status}: {}",
                crate::forge::clip(&platform_error(&v, &text), 200)
            ),
        }
    }
}

/// The readable part of a platform's error answer.
fn platform_error(v: &Value, text: &str) -> String {
    for p in [
        "/description",
        "/message",
        "/error/message",
        "/error",
        "/errors/0/message",
    ] {
        if let Some(s) = v.pointer(p).and_then(Value::as_str) {
            return s.to_string();
        }
    }
    text.trim().to_string()
}

/// The adapter for a kind.
pub fn adapter(kind: Kind, cfg: Value, sec: Value, webhook_url: &str) -> Box<dyn ChannelAdapter> {
    match kind {
        Kind::Telegram => Box::new(telegram::Telegram(Conf::new(
            kind,
            cfg,
            sec,
            telegram::BASE,
            webhook_url,
        ))),
        Kind::Discord => Box::new(discord::Discord(Conf::new(
            kind,
            cfg,
            sec,
            discord::BASE,
            webhook_url,
        ))),
        Kind::Matrix => {
            let hs = cfg["homeserver"].as_str().unwrap_or("").to_string();
            Box::new(matrix::Matrix(Conf::new(kind, cfg, sec, &hs, webhook_url)))
        }
        Kind::WhatsApp => Box::new(whatsapp::WhatsApp(Conf::new(
            kind,
            cfg,
            sec,
            whatsapp::BASE,
            webhook_url,
        ))),
        Kind::Line => Box::new(line::Line(Conf::new(
            kind,
            cfg,
            sec,
            line::BASE,
            webhook_url,
        ))),
        Kind::Sms => Box::new(twilio::Twilio(Conf::new(
            kind,
            cfg,
            sec,
            twilio::BASE,
            webhook_url,
        ))),
        Kind::NttCpaas => {
            let base = ntt::base_for(cfg["api_host"].as_str().unwrap_or(""));
            Box::new(ntt::Ntt(Conf::new(kind, cfg, sec, &base, webhook_url)))
        }
        Kind::Email => {
            let u = cfg["send_url"].as_str().unwrap_or("").to_string();
            Box::new(email::Email(Conf::new(kind, cfg, sec, &u, webhook_url)))
        }
        Kind::Vonage => Box::new(vonage::Vonage(Conf::new(
            kind,
            cfg,
            sec,
            vonage::BASE,
            webhook_url,
        ))),
        Kind::Plivo => Box::new(plivo::Plivo(Conf::new(
            kind,
            cfg,
            sec,
            plivo::BASE,
            webhook_url,
        ))),
        Kind::Solapi => Box::new(solapi::Solapi(Conf::new(
            kind,
            cfg,
            sec,
            solapi::BASE,
            webhook_url,
        ))),
        Kind::AwsSms => {
            let base = aws_sms::base_for(cfg["region"].as_str().unwrap_or("us-east-1"));
            Box::new(aws_sms::AwsSms(Conf::new(
                kind,
                cfg,
                sec,
                &base,
                webhook_url,
            )))
        }
    }
}

/// HMAC-SHA256 of a body, for the channels that sign that way.
pub fn hmac256(key: &[u8], body: &[u8]) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(key).expect("hmac takes any key");
    m.update(body);
    m.finalize().into_bytes().to_vec()
}

/// A string from a JSON string or number.
pub fn sid(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// Constant-time equality.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(subtle::ConstantTimeEq::ct_eq(a, b))
}

/// A random token of letters and digits.
fn token(n: usize) -> String {
    use rand::Rng;
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut r = rand::rngs::OsRng;
    (0..n).map(|_| A[r.gen_range(0..A.len())] as char).collect()
}

// MARK: the delivery engine

/// Who carries messages to the channels. Today that's the Tuyeres queue
/// here; when Syrup is present it can take over by implementing
/// `DeliveryEngine` and being chosen in `engine`.
pub trait DeliveryEngine {
    fn name(&self) -> &'static str;
    /// Queues one message for a person on their channels; answers how many
    /// were queued (0 when they have none, or don't want this kind).
    fn queue(&self, s: &Store, d: &Delivery) -> Result<usize>;
}

/// Something to tell a person.
#[derive(Debug, Clone, Default)]
pub struct Delivery {
    pub account: String,
    /// nudge, reminder, digest or mention.
    pub purpose: &'static str,
    pub text: String,
    pub space: Option<String>,
    pub post: Option<String>,
    /// The comment a reply should go under.
    pub comment: Option<String>,
    pub nudge: Option<String>,
    /// What it is, for the person's noise settings (feature `noise`);
    /// none goes out whatever they set.
    pub signal: Option<blastfurnace_proto::noise::Signal>,
    /// Who wrote what it's about, for per-source noise rules.
    pub author: Option<String>,
}

pub struct Tuyeres;

/// The engine in use. Only the built-in one exists today.
pub fn engine(_s: &Store) -> impl DeliveryEngine {
    Tuyeres
}

impl DeliveryEngine for Tuyeres {
    fn name(&self) -> &'static str {
        "tuyeres"
    }

    fn queue(&self, s: &Store, d: &Delivery) -> Result<usize> {
        let p = prefs(s, &d.account)?;
        // Urgent alerts (an app's urgent send, an SLA breach on a ticket
        // you own) skip the noise settings and quiet hours, and are the
        // only thing that may go out by NTT CPaaS SMS.
        let urgent =
            d.purpose == "urgent" || d.signal == Some(blastfurnace_proto::noise::Signal::SlaBreach);
        let want = match d.purpose {
            "nudge" => "nudges",
            "reminder" => "reminders",
            "digest" => "digests",
            "mention" => "mentions",
            _ => "",
        };
        if !urgent && !want.is_empty() && p["kinds"][want].as_bool() == Some(false) {
            return Ok(0);
        }
        // Reduce noise: what the person's level folds or hides stays in
        // the app (and in their digest).
        if let Some(sig) = d.signal.filter(|_| !urgent) {
            if !crate::everyday::noise::notifies(
                s,
                &d.account,
                sig,
                d.author.as_deref(),
                d.post.as_deref(),
            )? {
                return Ok(0);
            }
        }
        let chain = chain_for(s, &d.account, &p, urgent)?;
        let Some((first, rest)) = chain.split_first() else {
            return Ok(0);
        };
        let rest: Vec<&String> = if p["fallback"].as_bool() == Some(false) {
            vec![]
        } else {
            rest.iter().collect()
        };
        let now = now_ms();
        let me = crate::bellows::person(s, &d.account)?;
        let not_before = if !urgent && crate::bellows::quiet(&me, now) {
            quiet_end(&me, now)
        } else {
            now
        };
        let kind: String = s.conn().query_row(
            "SELECT kind FROM srv_tuyere_identities WHERE id = ?1",
            [first],
            |r| r.get(0),
        )?;
        let text = crate::guard::outbound(s, &d.text);
        s.conn().execute(
            "INSERT INTO srv_tuyere_outbox(id, account, identity, kind, purpose, text, space, post, comment, nudge, chain, not_before, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
            params![new_id("ob"), d.account, first, kind, if urgent { "urgent" } else { d.purpose }, text, d.space, d.post, d.comment, d.nudge,
                serde_json::to_string(&rest)?, not_before, now],
        )?;
        Ok(1)
    }
}

/// When a person's quiet time ends, from now.
fn quiet_end(p: &crate::bellows::Person, now: i64) -> i64 {
    let local = ((now / 60_000 + p.tz_offset) % 1440 + 1440) % 1440;
    let wait = (p.quiet_end - local).rem_euclid(1440);
    now - now % 60_000 + wait * 60_000
}

/// The identities to try, in the person's order: their chosen channels
/// first, then any other linked ones (oldest link first), skipping
/// channels that are switched off, and NTT CPaaS unless it is urgent.
fn chain_for(s: &Store, account: &str, p: &Value, urgent: bool) -> Result<Vec<String>> {
    let mut q = s.conn().prepare(
        "SELECT i.id, i.kind FROM srv_tuyere_identities i JOIN srv_tuyere_adapters a ON a.kind = i.kind
         WHERE i.account = ?1 AND a.enabled = 1 AND (?2 OR i.kind != 'ntt_cpaas') ORDER BY i.linked_at",
    )?;
    let linked: Vec<(String, String)> = q
        .query_map(params![account, urgent], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let order: Vec<String> = p["channels"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut out = vec![];
    if order.is_empty() {
        out.extend(linked.iter().map(|(id, _)| id.clone()));
    } else {
        for k in &order {
            out.extend(
                linked
                    .iter()
                    .filter(|(_, kk)| kk == k)
                    .map(|(id, _)| id.clone()),
            );
        }
    }
    Ok(out)
}

/// Wakes the sender.
static WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

pub fn wake() {
    WAKE.notify_one();
}

// MARK: hooks from the Bellows

/// A nudge or reminder that went out in the app: send it on the person's channels too.
#[allow(clippy::too_many_arguments)]
pub fn nudge(
    s: &Store,
    account: &str,
    nudge: &str,
    why: &str,
    space: &str,
    post: Option<&str>,
    comment: Option<&str>,
    reminder: bool,
) -> Result<usize> {
    let signal = if reminder {
        blastfurnace_proto::noise::Signal::Reminder
    } else {
        blastfurnace_proto::noise::Signal::BotPost
    };
    nudge_as(
        s, account, nudge, why, space, post, comment, reminder, signal,
    )
}

/// As [`nudge`], saying what it is for the person's noise settings (an SLA
/// breach always goes out; other Bellows nudges are a bot's).
#[allow(clippy::too_many_arguments)]
pub fn nudge_as(
    s: &Store,
    account: &str,
    nudge: &str,
    why: &str,
    space: &str,
    post: Option<&str>,
    comment: Option<&str>,
    reminder: bool,
    signal: blastfurnace_proto::noise::Signal,
) -> Result<usize> {
    let mut text = if reminder {
        format!("⏰ {}", why.trim())
    } else {
        format!("🔥 Bellows: {}", why.trim())
    };
    let space_name: Option<String> = s
        .conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?;
    if let Some(n) = space_name.filter(|_| post.is_some()) {
        text.push_str(&format!("\n({n})"));
    }
    text.push_str("\n\nReply to comment on it, or answer done, snooze 2h or not me.");
    engine(s).queue(
        s,
        &Delivery {
            account: account.into(),
            purpose: if reminder { "reminder" } else { "nudge" },
            text,
            space: Some(space.to_string()).filter(|x| !x.is_empty()),
            post: post.map(str::to_string),
            comment: comment.map(str::to_string),
            nudge: Some(nudge.to_string()),
            signal: Some(signal),
            author: None,
        },
    )
}

/// A digest that went out in the app.
pub fn digest(
    s: &Store,
    account: &str,
    space: &str,
    post: &str,
    title: &str,
    body: &str,
) -> Result<usize> {
    engine(s).queue(
        s,
        &Delivery {
            account: account.into(),
            purpose: "digest",
            text: format!("{title}\n\n{body}"),
            space: Some(space.into()),
            post: Some(post.into()),
            comment: None,
            nudge: None,
            signal: Some(blastfurnace_proto::noise::Signal::BotDigest),
            author: None,
        },
    )
}

/// @mentions since the last look go out to people who want them. Mentions
/// by @furnace (Bellows nudges) are already on their way as nudges.
fn mentions(s: &Store, bot: &str) -> Result<usize> {
    let cursor: Option<i64> = s
        .meta_get("tuyeres_mention_seq")?
        .and_then(|v| v.parse().ok());
    let Some(cursor) = cursor else {
        let last: i64 =
            s.conn()
                .query_row("SELECT coalesce(max(seq), 0) FROM mentions", [], |r| {
                    r.get(0)
                })?;
        s.meta_set("tuyeres_mention_seq", &last.to_string())?;
        return Ok(0);
    };
    let mut q = s.conn().prepare(
        "SELECT m.source, m.post, m.handle, m.author, m.seq, p.title, p.space FROM mentions m JOIN posts p ON p.id = m.post
         WHERE m.seq > ?1 ORDER BY m.seq LIMIT 200",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, String, String, String, i64, String, String)> = q
        .query_map([cursor], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut n = 0;
    let mut last = cursor;
    for (source, post, handle, author, seq, title, space) in rows {
        last = seq;
        if author == bot {
            continue;
        }
        let Some(who) = s.account_by_handle(&handle)? else {
            continue;
        };
        if who.id == author || who.agent || s.role(&space, &who.id)?.is_none() {
            continue;
        }
        // Muted with mentions off: nothing goes out.
        if crate::everyday::personal::muted(s, &who.id, &space, &post)? == Some(false) {
            continue;
        }
        let is_comment = source != post;
        let body: String = if is_comment {
            s.conn()
                .query_row(
                    "SELECT body FROM comments WHERE id = ?1 AND deleted = 0",
                    [&source],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default()
        } else {
            s.conn()
                .query_row("SELECT body FROM posts WHERE id = ?1", [&post], |r| {
                    r.get(0)
                })
                .optional()?
                .unwrap_or_default()
        };
        let by = s.person(&author)?;
        let by_id = by.id.clone();
        let text = format!(
            "💬 {} mentioned you in “{title}”:\n{}\n\nReply to answer in the thread.",
            by.name,
            crate::forge::clip(body.trim(), 500)
        );
        n += engine(s).queue(
            s,
            &Delivery {
                account: who.id,
                purpose: "mention",
                text,
                space: Some(space),
                post: Some(post),
                comment: is_comment.then_some(source),
                nudge: None,
                signal: Some(blastfurnace_proto::noise::Signal::Mention),
                author: Some(by_id),
            },
        )?;
    }
    s.meta_set("tuyeres_mention_seq", &last.to_string())?;
    Ok(n)
}

// MARK: adapters, as stored

struct Row {
    kind: Kind,
    enabled: bool,
    inbound: bool,
    cfg: Value,
    sec: Value,
    key: String,
    cursor: Option<String>,
}

fn load(s: &Store, kind: Kind) -> Result<Option<Row>> {
    Ok(s
        .conn()
        .query_row(
            "SELECT enabled, inbound, config, secret, hook_key, cursor FROM srv_tuyere_adapters WHERE kind = ?1",
            [kind.id()],
            |r| {
                Ok(Row {
                    kind,
                    enabled: r.get(0)?,
                    inbound: r.get(1)?,
                    cfg: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(json!({})),
                    sec: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(json!({})),
                    key: r.get(4)?,
                    cursor: r.get(5)?,
                })
            },
        )
        .optional()?)
}

fn webhook_url(srv: &Server, kind: Kind, key: &str) -> String {
    format!(
        "{}/v1/channels/hook/{}/{key}",
        srv.config.public_url.trim_end_matches('/'),
        kind.id()
    )
}

impl Row {
    fn adapter(&self, srv: &Server) -> Box<dyn ChannelAdapter> {
        adapter(
            self.kind,
            self.cfg.clone(),
            self.sec.clone(),
            &webhook_url(srv, self.kind, &self.key),
        )
    }
}

/// Whether the email channel is on and can send: a relay and a from
/// address. Asked often (every sync answer), so it makes no HTTP client.
pub(crate) fn email_sends(s: &Store) -> Result<bool> {
    Ok(load(s, Kind::Email)?.is_some_and(|r| {
        let has = |k: &str, what: &str| r.cfg[k].as_str().is_some_and(|v| v.contains(what));
        r.enabled && (has("send_url", "://") || has("base", "://")) && has("from", "@")
    }))
}

/// The email channel for project mail (`crate::mail`): its adapter and
/// inbound secret, or None when it isn't set up or is switched off.
pub(crate) fn email_channel(srv: &Server, s: &Store) -> Result<Option<(email::Email, String)>> {
    let Some(r) = load(s, Kind::Email)? else {
        return Ok(None);
    };
    if !r.enabled {
        return Ok(None);
    }
    let secret = r.sec["inbound_secret"].as_str().unwrap_or("").to_string();
    let url = r.cfg["send_url"].as_str().unwrap_or("").to_string();
    let conf = Conf::new(
        Kind::Email,
        r.cfg.clone(),
        r.sec.clone(),
        &url,
        &webhook_url(srv, Kind::Email, &r.key),
    );
    Ok(Some((email::Email(conf), secret)))
}

/// A test stand-in's address: only http://127.0.0.1 in debug builds.
fn safe_test_base(u: &str) -> bool {
    cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:")
}

/// Every channel, for admins: what is set up, never the secrets.
pub fn list_adapters(srv: &Server, s: &Store) -> Result<Value> {
    let mut out = vec![];
    for k in Kind::ALL {
        let row = load(s, k)?;
        let err: Option<String> = s
            .conn()
            .query_row(
                "SELECT error FROM srv_tuyere_adapters WHERE kind = ?1",
                [k.id()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let caps = adapter(k, json!({}), json!({}), "").caps();
        let linked: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_tuyere_identities WHERE kind = ?1",
            [k.id()],
            |r| r.get(0),
        )?;
        let mut v = json!({"kind": k.id(), "name": k.name(), "configured": row.is_some(), "capabilities": caps.json(), "linked": linked});
        if let Some(r) = row {
            let mut cfg = json!({});
            for key in k.config_keys().iter().chain(["base"].iter()) {
                if let Some(x) = r.cfg.get(*key) {
                    cfg[*key] = x.clone();
                }
            }
            let has: Vec<&str> = k
                .secret_keys()
                .iter()
                .copied()
                .filter(|key| r.sec[*key].as_str().is_some_and(|x| !x.is_empty()))
                .collect();
            v["enabled"] = json!(r.enabled);
            v["inbound"] = json!(r.inbound);
            v["config"] = cfg;
            v["secrets_set"] = json!(has);
            v["webhook_url"] = json!(webhook_url(srv, k, &r.key));
            v["error"] = json!(err);
            if k == Kind::NttCpaas {
                v["month_spent_yen"] = json!(spent(s, &ntt::month_jst(now_ms()))?);
                v["monthly_cap_yen"] = json!(ntt::monthly_cap(&r.cfg));
            }
        }
        out.push(v);
    }
    Ok(json!(out))
}

/// Saves a channel's settings (admins), checking the credentials with the
/// platform. Secrets the server generated are shown in `show_once`.
pub async fn set_adapter(srv: &Shared, actor: &str, b: &Value) -> Result<Value> {
    let kind = b["kind"].as_str().and_then(Kind::parse).with_context(|| {
        format!(
            "invalid: kind is one of {}",
            Kind::ALL.map(|k| k.id()).join(", ")
        )
    })?;
    let existing = srv.with_store(|s| load(s, kind))?;
    let (mut cfg, mut sec, key) = match &existing {
        Some(r) => (r.cfg.clone(), r.sec.clone(), r.key.clone()),
        None => (json!({}), json!({}), token(32)),
    };
    let mut changed = existing.is_none();
    // Settings may come flat, or inside `config`.
    let mut given = b.clone();
    if let Some(c) = b["config"].as_object() {
        for (k, v) in c {
            given[k] = v.clone();
        }
    }
    for k in kind.secret_keys() {
        if let Some(v) = given[*k].as_str() {
            let v = v.trim();
            ensure!(v.len() < 4096, "invalid: {k} is too long");
            if v.is_empty() {
                sec.as_object_mut().map(|o| o.remove(*k));
            } else {
                sec[*k] = json!(v);
            }
            changed = true;
        }
    }
    for k in kind.config_keys() {
        if let Some(v) = given.get(*k).filter(|v| !v.is_null()) {
            ensure!(v.to_string().len() < 2048, "invalid: {k} is too long");
            if v.as_str() == Some("") {
                cfg.as_object_mut().map(|o| o.remove(*k));
            } else {
                cfg[*k] = v.clone();
            }
            changed = true;
        }
    }
    if let Some(base) = given["base"].as_str() {
        ensure!(safe_test_base(base), "invalid: base is only for tests");
        cfg["base"] = json!(base.trim_end_matches('/'));
        changed = true;
    }
    if let Some(u) = cfg["events_url"].as_str() {
        ensure!(
            events_url_ok(u),
            "invalid: events_url must be an https:// address, or http://127.0.0.1 or http://[::1] on this machine"
        );
    }
    for k in ["homeserver", "send_url"] {
        if let Some(u) = cfg[k].as_str() {
            ensure!(
                u.starts_with("https://") || safe_test_base(u),
                "invalid: {k} must be an https:// address"
            );
            cfg[k] = json!(u.trim_end_matches('/'));
        }
    }
    if let Some(h) = cfg["api_host"].as_str() {
        let h = h
            .trim()
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        ensure!(
            ntt::good_host(&h),
            "invalid: api_host is your tenant's NTT CPaaS API host, such as abc123.ibapi.nttcpaas.com"
        );
        cfg["api_host"] = json!(h);
    }
    if let Some(v) = cfg.get("numbers") {
        let ok = v
            .as_array()
            .is_some_and(|a| a.len() <= 50 && a.iter().all(|n| n.as_str().is_some_and(e164)));
        ensure!(
            ok,
            "invalid: numbers is a list of up to 50 E.164 numbers the channel sends from"
        );
    }
    if let Some(v) = cfg.get("countries") {
        let ok = v.as_array().is_some_and(|a| {
            a.len() <= 50
                && a.iter()
                    .all(|p| p.as_str().is_some_and(textsend::good_prefix))
        });
        ensure!(
            ok,
            "invalid: countries is a list of up to 50 calling codes the channel takes texts for, such as [\"+82\"]"
        );
    }
    if let Some(v) = cfg.get("opt_out") {
        ensure!(
            v.as_str() == Some("provider"),
            "invalid: opt_out is \"provider\": the account itself stops texts to people who reply STOP"
        );
    }
    if let Some(v) = cfg.get("api_send") {
        ensure!(v.is_boolean(), "invalid: api_send is true or false");
    }
    if let Some(r) = cfg["region"].as_str() {
        ensure!(
            aws_sms::good_region(r),
            "invalid: region is an AWS region, such as ap-northeast-1"
        );
    }
    if let Some(id) = cfg["auth_id"].as_str() {
        ensure!(
            plivo::good_id(id),
            "invalid: auth_id is the Plivo account's Auth ID"
        );
    }
    if kind == Kind::Solapi {
        if let Some(f) = cfg["from"].as_str() {
            ensure!(
                solapi::domestic(f).is_some(),
                "invalid: from is a Korean number registered on the SOLAPI account, in E.164 (+8221234567)"
            );
        }
    }
    for k in ["monthly_cap_yen", "yen_per_message"] {
        if let Some(v) = cfg.get(k) {
            ensure!(
                v.as_i64().is_some_and(|n| (0..=10_000_000).contains(&n)),
                "invalid: {k} is a whole number of yen"
            );
        }
    }
    if let Some(n) = given["inbound_per_minute"].as_i64() {
        ensure!(
            (1..=10_000).contains(&n),
            "invalid: inbound_per_minute is 1 to 10000"
        );
        cfg["inbound_per_minute"] = json!(n);
    }
    let mut shown = json!({});
    if !cfg["events_url"].as_str().unwrap_or("").is_empty()
        && sec["events_secret"].as_str().unwrap_or("").is_empty()
    {
        let t = crate::t3code::new_webhook_secret();
        sec["events_secret"] = json!(t);
        shown["events_secret"] = json!(t);
        changed = true;
    }
    for k in kind.generated() {
        if sec[*k].as_str().unwrap_or("").is_empty() {
            let t = token(40);
            sec[*k] = json!(t);
            shown[*k] = json!(t);
            changed = true;
        }
    }
    // NTT CPaaS stays off until an admin turns it on.
    let enabled = given["enabled"].as_bool().unwrap_or(
        existing
            .as_ref()
            .map(|r| r.enabled)
            .unwrap_or(kind != Kind::NttCpaas),
    );
    // Providers that only send take nothing in, so nobody links to them.
    let inbound = !kind.sends_only()
        && given["inbound"]
            .as_bool()
            .unwrap_or(existing.as_ref().map(|r| r.inbound).unwrap_or(true));
    if enabled && changed {
        for k in kind.required() {
            ensure!(
                !sec[*k].as_str().unwrap_or("").is_empty()
                    || !cfg[*k].as_str().unwrap_or("").is_empty(),
                "invalid: {} needs {k}",
                kind.name()
            );
        }
        // Check the credentials, and register the webhook where we can.
        if given["skip_check"].as_bool() != Some(true) {
            let a = adapter(
                kind,
                cfg.clone(),
                sec.clone(),
                &webhook_url(srv, kind, &key),
            );
            let learnt = a.setup().await?;
            if let Some(o) = learnt.as_object() {
                for (k, v) in o {
                    cfg[k] = v.clone();
                }
            }
        }
    }
    let actor = actor.to_string();
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_tuyere_adapters(kind, enabled, inbound, config, secret, hook_key, error, updated_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)
             ON CONFLICT(kind) DO UPDATE SET enabled = excluded.enabled, inbound = excluded.inbound, config = excluded.config,
               secret = excluded.secret, error = NULL, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
            params![kind.id(), enabled, inbound, cfg.to_string(), sec.to_string(), key, actor, now_ms()],
        )?;
        db::audit(
            s,
            &actor,
            "channel_adapter_set",
            &format!("{} enabled={enabled} inbound={inbound}", kind.id()),
        )
    })?;
    let mut out = srv.with_store(|s| list_adapters(srv, s))?;
    let mut one = out
        .as_array_mut()
        .and_then(|a| {
            a.iter_mut()
                .find(|v| v["kind"] == kind.id())
                .map(|v| v.take())
        })
        .unwrap_or_default();
    if shown.as_object().is_some_and(|o| !o.is_empty()) {
        one["show_once"] = shown;
    }
    Ok(one)
}

// MARK: links

fn code_hash(code: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(
        code.trim().to_ascii_uppercase().as_bytes(),
    ))
}

/// A one-time code for a person to send to a channel's bot.
pub fn link_code(srv: &Server, s: &Store, account: &str, kind: &str) -> Result<Value> {
    let kind = Kind::parse(kind).context("invalid: no such channel")?;
    let row = load(s, kind)?
        .filter(|r| r.enabled && r.inbound)
        .with_context(|| format!("not found: {} isn't set up on this server", kind.name()))?;
    use rand::Rng;
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut r = rand::rngs::OsRng;
    let code: String = "BF"
        .chars()
        .chain((0..8).map(|_| A[r.gen_range(0..A.len())] as char))
        .collect();
    let expires = now_ms() + CODE_TTL;
    s.conn().execute(
        "DELETE FROM srv_tuyere_codes WHERE (account = ?1 AND kind = ?2) OR expires_at < ?3",
        params![account, kind.id(), now_ms()],
    )?;
    s.conn().execute(
        "INSERT INTO srv_tuyere_codes(hash, account, kind, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![code_hash(&code), account, kind.id(), expires],
    )?;
    let how = row.adapter(srv).how_to_link(&code);
    Ok(json!({"kind": kind.id(), "code": code, "expires_at": expires, "how": how}))
}

/// A link code anywhere in a message.
fn find_code(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| {
            w.len() == 10
                && w[..2].eq_ignore_ascii_case("bf")
                && w.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_uppercase)
}

pub fn identities(s: &Store, account: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id, kind, external, name, linked_at, last_inbound FROM srv_tuyere_identities WHERE account = ?1 ORDER BY linked_at",
    )?;
    let v: Vec<Value> = q
        .query_map([account], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "external": r.get::<_, String>(2)?,
                "name": r.get::<_, String>(3)?, "linked_at": r.get::<_, i64>(4)?, "last_inbound": r.get::<_, Option<i64>>(5)?}))
        })?
        .collect::<Result<_, _>>()?;
    let mut q = s.conn().prepare(
        "SELECT kind FROM srv_tuyere_adapters WHERE enabled = 1 AND inbound = 1 ORDER BY kind",
    )?;
    let available: Vec<Value> = q
        .query_map([], |r| r.get::<_, String>(0))?
        .filter_map(|k| k.ok())
        .filter_map(|k| Kind::parse(&k))
        .map(|k| json!({"kind": k.id(), "name": k.name()}))
        .collect();
    Ok(json!({"identities": v, "available": available}))
}

pub fn unlink(s: &Store, account: &str, id: &str) -> Result<()> {
    let n = s.conn().execute(
        "DELETE FROM srv_tuyere_identities WHERE (id = ?1 OR kind = ?1) AND account = ?2",
        params![id, account],
    )?;
    ensure!(n > 0, "not found");
    s.conn().execute(
        "UPDATE srv_tuyere_outbox SET status = 'failed', reason = 'unlinked', updated_at = ?2
         WHERE account = ?1 AND status = 'queued' AND identity NOT IN (SELECT id FROM srv_tuyere_identities)",
        params![account, now_ms()],
    )?;
    Ok(())
}

// MARK: preferences

const PURPOSES: [&str; 4] = ["digests", "mentions", "nudges", "reminders"];

/// A person's delivery preference, with their Bellows quiet hours.
pub fn prefs(s: &Store, account: &str) -> Result<Value> {
    let stored: Value = s
        .conn()
        .query_row(
            "SELECT json FROM srv_tuyere_prefs WHERE account = ?1",
            [account],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(json!({}));
    let mut kinds = json!({});
    for k in PURPOSES {
        kinds[k] = json!(stored["kinds"][k].as_bool().unwrap_or(true));
    }
    let p = crate::bellows::person_prefs(s, account)?;
    let hhmm = |m: i64| format!("{:02}:{:02}", m / 60, m % 60);
    Ok(json!({
        "channels": stored["channels"].as_array().cloned().unwrap_or_default(),
        "fallback": stored["fallback"].as_bool().unwrap_or(true),
        "kinds": kinds,
        "quiet_start": hhmm(p.quiet_start), "quiet_end": hhmm(p.quiet_end),
        "tz_offset": p.tz_offset, "digest_hour": p.digest_hour,
    }))
}

pub fn set_prefs(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let mut stored = prefs(s, account)?;
    if let Some(ch) = b.get("channels") {
        let a = ch.as_array().context("invalid: channels is a list")?;
        let mut v = vec![];
        for c in a {
            let k = c
                .as_str()
                .and_then(Kind::parse)
                .with_context(|| format!("invalid: {c} isn't a channel"))?;
            if !v.contains(&k.id()) {
                v.push(k.id());
            }
        }
        stored["channels"] = json!(v);
    }
    if let Some(f) = b.get("fallback") {
        stored["fallback"] = json!(f.as_bool().context("invalid: fallback is true or false")?);
    }
    if let Some(k) = b.get("kinds") {
        let o = k
            .as_object()
            .context("invalid: kinds is {nudges, reminders, digests, mentions}")?;
        for (name, on) in o {
            ensure!(
                PURPOSES.contains(&name.as_str()),
                "invalid: kinds are {}",
                PURPOSES.join(", ")
            );
            stored["kinds"][name] =
                json!(on.as_bool().context("invalid: kinds take true or false")?);
        }
    }
    // Quiet hours and the digest hour are the Bellows'.
    let mut bel = json!({});
    for k in ["quiet_start", "quiet_end", "tz_offset", "digest_hour"] {
        if let Some(v) = b.get(k) {
            bel[k] = v.clone();
        }
    }
    if bel.as_object().is_some_and(|o| !o.is_empty()) {
        crate::bellows::set_person(s, account, &bel)?;
    }
    let keep = json!({"channels": stored["channels"], "fallback": stored["fallback"], "kinds": stored["kinds"]});
    s.conn().execute(
        "INSERT INTO srv_tuyere_prefs(account, json) VALUES (?1, ?2) ON CONFLICT(account) DO UPDATE SET json = excluded.json",
        params![account, keep.to_string()],
    )?;
    prefs(s, account)
}

pub fn receipts(s: &Store, account: &str, limit: i64) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id, kind, purpose, status, reason, space, post, nudge, attempts, fallback_from, created_at, updated_at
         FROM srv_tuyere_outbox WHERE account = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2",
    )?;
    let v: Vec<Value> = q
        .query_map(params![account, limit.clamp(1, 500)], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "purpose": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?, "reason": r.get::<_, Option<String>>(4)?, "space": r.get::<_, Option<String>>(5)?,
                "post": r.get::<_, Option<String>>(6)?, "nudge": r.get::<_, Option<String>>(7)?, "attempts": r.get::<_, i64>(8)?,
                "fallback_from": r.get::<_, Option<String>>(9)?, "at": r.get::<_, i64>(10)?, "updated_at": r.get::<_, i64>(11)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

// MARK: sending

struct Due {
    id: String,
    account: String,
    identity: String,
    kind: String,
    purpose: String,
    text: String,
    nudge: Option<String>,
    reply_token: Option<String>,
    chain: Vec<String>,
    attempts: i64,
}

/// Sends what is due. Answers how many went.
pub async fn drain(srv: &Shared) -> Result<usize> {
    let now = now_ms();
    let due: Vec<Due> = srv.with_store(|s| {
        let mut q = s.conn().prepare(
            "SELECT id, account, identity, kind, purpose, text, nudge, reply_token, chain, attempts FROM srv_tuyere_outbox
             WHERE status = 'queued' AND not_before <= ?1 ORDER BY created_at LIMIT 50",
        )?;
        let v = q
            .query_map([now], |r| {
                Ok(Due {
                    id: r.get(0)?,
                    account: r.get(1)?,
                    identity: r.get(2)?,
                    kind: r.get(3)?,
                    purpose: r.get(4)?,
                    text: r.get(5)?,
                    nudge: r.get(6)?,
                    reply_token: r.get(7)?,
                    chain: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                    attempts: r.get(9)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    let mut sent = 0;
    for d in due {
        let ready = srv.with_store(|s| {
            let Some(kind) = Kind::parse(&d.kind) else {
                return Ok(Err("no such channel".to_string()));
            };
            let row = match load(s, kind)? {
                Some(r) if r.enabled => r,
                _ => return Ok(Err(format!("{} is switched off", kind.name()))),
            };
            let ident: Option<(String, Option<i64>, String)> = s
                .conn()
                .query_row(
                    "SELECT address, last_inbound, external FROM srv_tuyere_identities WHERE id = ?1 AND account = ?2",
                    params![d.identity, d.account],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((address, last_in, person)) = ident else {
                return Ok(Err("unlinked".to_string()));
            };
            // On Telegram a person's private chat has their own id. Servers
            // up to 1.0.7 could keep a group's id here instead.
            let address = if kind == Kind::Telegram {
                person.clone()
            } else {
                address
            };
            if kind == Kind::NttCpaas {
                if d.purpose != "urgent" {
                    return Ok(Err("NTT CPaaS SMS carries urgent alerts only".to_string()));
                }
                if let Err(e) = spend(s, &row.cfg, &d.id, &d.text) {
                    return Ok(Err(e.to_string()));
                }
            }
            s.conn().execute(
                "UPDATE srv_tuyere_outbox SET status = 'sending', attempts = attempts + 1, updated_at = ?2 WHERE id = ?1",
                params![d.id, now_ms()],
            )?;
            Ok(Ok((row.adapter(srv), address, last_in, person)))
        })?;
        let (a, address, last_in, person) = match ready {
            Ok(x) => x,
            Err(reason) => {
                srv.with_store(|s| fail(s, &d.id, &reason, &d.chain))?;
                continue;
            }
        };
        let window = a.caps().window_hours.unwrap_or(0) as i64 * 3_600_000;
        let mut buttons = vec![];
        if a.caps().buttons && d.nudge.is_some() {
            buttons.push(("Done".to_string(), format!("done:{}", d.id)));
            buttons.push(("Snooze 1 day".to_string(), format!("snooze:{}", d.id)));
        }
        let max = a.caps().max_len;
        let text = if d.text.chars().count() > max {
            format!("{}…", d.text.chars().take(max - 1).collect::<String>())
        } else {
            d.text.clone()
        };
        let out = Outgoing {
            id: d.id.clone(),
            address,
            person,
            text,
            buttons,
            reply_token: d.reply_token.clone(),
            in_window: d.purpose == "answer" || last_in.is_some_and(|t| now_ms() - t < window),
            subject: match d.purpose.as_str() {
                "digest" => "Your Blastfurnace digest".into(),
                "mention" => "You were mentioned in Blastfurnace".into(),
                _ => "Blastfurnace".into(),
            },
            rich: None,
            from: None,
        };
        let r = a.send(&out).await;
        srv.with_store(|s| {
            match r {
                Ok(done) => {
                    s.conn().execute(
                        "UPDATE srv_tuyere_outbox SET status = 'sent', platform_id = ?2, reason = NULL, reply_token = NULL, updated_at = ?3 WHERE id = ?1",
                        params![d.id, done.platform_id, now_ms()],
                    )?;
                    if let Some(addr) = done.address {
                        s.conn().execute(
                            "UPDATE srv_tuyere_identities SET address = ?2 WHERE id = ?1",
                            params![d.identity, addr],
                        )?;
                    }
                    sent += 1;
                }
                Err(e) => {
                    let msg = e.to_string();
                    match msg.strip_prefix("retry: ") {
                        Some(m) if d.attempts + 1 < ATTEMPTS => {
                            let wait = 60_000 * 5i64.pow(d.attempts as u32);
                            s.conn().execute(
                                "UPDATE srv_tuyere_outbox SET status = 'queued', reason = ?2, not_before = ?3, updated_at = ?4 WHERE id = ?1",
                                params![d.id, m, now_ms() + wait, now_ms()],
                            )?;
                        }
                        Some(m) => fail(s, &d.id, m, &d.chain)?,
                        None => fail(s, &d.id, &msg, &d.chain)?,
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(sent)
}

/// Marks a message failed and hands it to the next channel in its chain.
fn fail(s: &Store, id: &str, reason: &str, chain: &[String]) -> Result<()> {
    let now = now_ms();
    s.conn().execute(
        "UPDATE srv_tuyere_outbox SET status = 'failed', reason = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, crate::forge::clip(reason, 300), now],
    )?;
    let Some((next, rest)) = chain.split_first() else {
        return Ok(());
    };
    let kind: Option<String> = s
        .conn()
        .query_row(
            "SELECT kind FROM srv_tuyere_identities WHERE id = ?1",
            [next],
            |r| r.get(0),
        )
        .optional()?;
    let Some(kind) = kind else {
        return fail(s, id, reason, rest);
    };
    s.conn().execute(
        "INSERT INTO srv_tuyere_outbox(id, account, identity, kind, purpose, text, space, post, comment, nudge, chain, fallback_from, not_before, created_at, updated_at)
         SELECT ?2, account, ?3, ?4, purpose, text, space, post, comment, nudge, ?5, id, ?6, ?6, ?6 FROM srv_tuyere_outbox WHERE id = ?1",
        params![id, new_id("ob"), next, kind, serde_json::to_string(rest)?, now],
    )?;
    Ok(())
}

/// Counts one NTT CPaaS message against the month's yen cap, or refuses
/// it when the cap would be passed. Counted when it goes out, whatever
/// NTT CPaaS says afterwards.
pub(crate) fn spend(s: &Store, cfg: &Value, id: &str, text: &str) -> Result<i64> {
    let counted: Option<i64> = s
        .conn()
        .query_row("SELECT parts FROM srv_sms_spend WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    if let Some(p) = counted {
        return Ok(p);
    }
    let month = ntt::month_jst(now_ms());
    let per = cfg["yen_per_message"]
        .as_i64()
        .unwrap_or(ntt::DEFAULT_YEN_PER_PART);
    let parts = ntt::parts(text);
    let yen = parts * per;
    let cap = ntt::monthly_cap(cfg);
    let used = spent(s, &month)?;
    ensure!(
        used + yen <= cap,
        "over cap: this month's NTT CPaaS SMS cap ({cap} yen) is reached; it starts again next month, or an admin raises monthly_cap_yen"
    );
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_sms_spend(id, provider, month, parts, yen, at) VALUES (?1, 'ntt_cpaas', ?2, ?3, ?4, ?5)",
        params![id, month, parts, yen, now_ms()],
    )?;
    Ok(parts)
}

/// Yen spent on NTT CPaaS SMS in a month.
fn spent(s: &Store, month: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT coalesce(sum(yen), 0) FROM srv_sms_spend WHERE provider = 'ntt_cpaas' AND month = ?1",
        [month],
        |r| r.get(0),
    )?)
}

/// A platform's receipt: only moves forward (sent → delivered → read), or to failed.
fn apply_status(s: &Store, kind: Kind, u: &StatusUpdate) -> Result<()> {
    let row: Option<(String, String, String)> = s
        .conn()
        .query_row(
            "SELECT id, status, chain FROM srv_tuyere_outbox WHERE kind = ?1 AND platform_id = ?2",
            params![kind.id(), u.platform_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, was, chain)) = row else {
        return Ok(());
    };
    let rank = |s: &str| match s {
        "sent" => 1,
        "delivered" => 2,
        "read" => 3,
        _ => 0,
    };
    if u.status == "failed" {
        if was != "failed" {
            let chain: Vec<String> = serde_json::from_str(&chain).unwrap_or_default();
            fail(
                s,
                &id,
                u.reason
                    .as_deref()
                    .unwrap_or("the platform couldn't deliver it"),
                &chain,
            )?;
        }
    } else if rank(u.status) > rank(&was) && was != "failed" {
        s.conn().execute(
            "UPDATE srv_tuyere_outbox SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, u.status, now_ms()],
        )?;
    }
    Ok(())
}

/// Finds new @mentions and queues them now, as the background loop does.
/// For tests: no route reaches it.
#[doc(hidden)]
pub fn scan_mentions(srv: &Server) -> Result<usize> {
    let bot = srv.bot.account.clone();
    srv.with_store(|s| mentions(s, &bot))
}

/// Sends queued messages, finds mentions and polls Matrix, every few
/// seconds or as soon as something is queued.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut last_poll = Instant::now() - Duration::from_secs(60);
        loop {
            let _ = tokio::time::timeout(Duration::from_secs(15), WAKE.notified()).await;
            let bot = srv.bot.account.clone();
            if let Err(e) = srv.with_store(|s| mentions(s, &bot)) {
                crate::report!("tuyeres: mentions: {e:#}");
            }
            if last_poll.elapsed() >= Duration::from_secs(20) {
                last_poll = Instant::now();
                if let Err(e) = poll_all(&srv).await {
                    crate::report!("tuyeres: poll: {e:#}");
                }
            }
            if let Err(e) = drain(&srv).await {
                crate::report!("tuyeres: send: {e:#}");
            }
            if let Err(e) = hand_on_due(&srv).await {
                crate::report!("tuyeres: handing texts on: {e:#}");
            }
        }
    });
}

/// Polls the channels that poll (Matrix).
pub async fn poll_all(srv: &Shared) -> Result<()> {
    for kind in [Kind::Matrix] {
        let Some(row) = srv.with_store(|s| load(s, kind))? else {
            continue;
        };
        if !row.enabled {
            continue;
        }
        let a = row.adapter(srv);
        match a.poll(row.cursor.as_deref()).await {
            Ok(p) => {
                let cursor = p.cursor.clone();
                let msgs = if row.inbound { p.messages } else { vec![] };
                let answers = handle(srv, kind, msgs, p.statuses, false)?;
                let _ = answers;
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_tuyere_adapters SET cursor = ?2, error = NULL WHERE kind = ?1",
                        params![kind.id(), cursor],
                    )?;
                    Ok(())
                })?;
            }
            Err(e) => {
                let m = e.to_string();
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_tuyere_adapters SET error = ?2 WHERE kind = ?1",
                        params![kind.id(), m],
                    )?;
                    Ok(())
                })?;
            }
        }
    }
    wake();
    Ok(())
}

// MARK: inbound

/// Requests per minute, per key.
static LIMITS: LazyLock<Mutex<HashMap<String, (Instant, u32)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether one more request under `key` fits in `per_minute`.
fn allow(key: &str, per_minute: u32) -> bool {
    let mut m = LIMITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if m.len() > 10_000 {
        m.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(60));
    }
    let e = m.entry(key.to_string()).or_insert((now, 0));
    if now.duration_since(e.0) >= Duration::from_secs(60) {
        *e = (now, 0);
    }
    e.1 += 1;
    e.1 <= per_minute
}

/// Inbound messages a minute from one person on one channel.
const PER_IDENTITY: u32 = 12;

/// Handles messages and receipts from a channel; answers (address,
/// reply_token, text) for each message that gets an answer. Answers are
/// queued to go back on the channel unless `inline` (Discord answers in
/// the webhook's response).
fn handle(
    srv: &Shared,
    kind: Kind,
    msgs: Vec<InMsg>,
    statuses: Vec<StatusUpdate>,
    inline: bool,
) -> Result<Vec<String>> {
    let mut answers = vec![];
    for u in &statuses {
        srv.with_store(|s| apply_status(s, kind, u))?;
    }
    for m in msgs {
        if !allow(&format!("{}:{}", kind.id(), m.user), PER_IDENTITY) {
            continue;
        }
        let r = srv.with_store(|s| one(srv, s, kind, &m));
        let answer = match r {
            Ok(a) => a,
            Err(e) => {
                crate::report!("tuyeres: {} inbound: {e:#}", kind.id());
                Some("Sorry, that didn't work; try again in the app.".to_string())
            }
        };
        let Some(text) = answer else { continue };
        if inline {
            answers.push(text);
        } else {
            srv.with_store(|s| queue_answer(s, kind, &m, &text))?;
        }
    }
    if !inline {
        wake();
    }
    Ok(answers)
}

/// An answer to a person, on the channel they wrote from.
fn queue_answer(s: &Store, kind: Kind, m: &InMsg, text: &str) -> Result<()> {
    // NTT CPaaS carries urgent alerts only: the bot doesn't answer there.
    if kind == Kind::NttCpaas {
        return Ok(());
    }
    let ident: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT id, account FROM srv_tuyere_identities WHERE kind = ?1 AND external = ?2",
            params![kind.id(), m.user],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // People who aren't linked get answers too (to a code), at their address.
    let (identity, account) = match ident {
        Some(x) => x,
        None => return Ok(()),
    };
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_tuyere_outbox(id, account, identity, kind, purpose, text, reply_token, not_before, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'answer', ?5, ?6, ?7, ?7, ?7)",
        params![new_id("ob"), account, identity, kind.id(), text, m.reply_token, now],
    )?;
    Ok(())
}

/// What a message is about: the outbox row it answers.
struct About {
    id: String,
    space: Option<String>,
    post: Option<String>,
    comment: Option<String>,
    nudge: Option<String>,
}

fn context(
    s: &Store,
    kind: Kind,
    identity: &str,
    m: &InMsg,
    button_ob: Option<&str>,
) -> Result<Option<About>> {
    let pick = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> Result<Option<About>> {
        Ok(s.conn()
            .query_row(sql, p, |r| {
                Ok(About {
                    id: r.get(0)?,
                    space: r.get(1)?,
                    post: r.get(2)?,
                    comment: r.get(3)?,
                    nudge: r.get(4)?,
                })
            })
            .optional()?)
    };
    const COLS: &str = "SELECT id, space, post, comment, nudge FROM srv_tuyere_outbox";
    if let Some(ob) = button_ob {
        return pick(
            &format!("{COLS} WHERE id = ?1 AND identity = ?2"),
            &[&ob, &identity],
        );
    }
    if let Some(r) = &m.reply_to {
        let c = pick(
            &format!("{COLS} WHERE kind = ?1 AND platform_id = ?2 AND identity = ?3"),
            &[&kind.id(), r, &identity],
        )?;
        if c.is_some() {
            return Ok(c);
        }
    }
    pick(
        &format!(
            "{COLS} WHERE identity = ?1 AND post IS NOT NULL AND status IN ('sent', 'delivered', 'read') AND created_at > ?2
             ORDER BY created_at DESC, rowid DESC LIMIT 1"
        ),
        &[&identity, &(now_ms() - CONTEXT_WINDOW)],
    )
}

/// A command for a nudge.
#[derive(Debug, PartialEq)]
enum Command {
    Done,
    NotMe,
    Snooze(i64),
    Stop,
    Approve,
}

fn command(text: &str) -> Option<Command> {
    let t = text
        .trim()
        .trim_start_matches('/')
        .trim_end_matches(['.', '!'])
        .to_lowercase();
    let mut w = t.split_whitespace();
    let first = w.next()?;
    let rest: Vec<&str> = w.collect();
    match (first, rest.as_slice()) {
        ("done", []) | ("✅", []) => Some(Command::Done),
        ("not", ["me"]) | ("notme", []) => Some(Command::NotMe),
        ("stop", []) | ("unlink", []) => Some(Command::Stop),
        ("approve", _) | ("approved", _) | ("lgtm", []) => Some(Command::Approve),
        ("snooze", []) => Some(Command::Snooze(24)),
        ("snooze", [d]) => duration_hours(d).map(Command::Snooze),
        ("snooze", [n, u]) => duration_hours(&format!("{n}{u}")).map(Command::Snooze),
        _ => None,
    }
}

/// Hours from `2h`, `90m`, `1d`, `3days`, `1w`.
fn duration_hours(d: &str) -> Option<i64> {
    let i = d.find(|c: char| !c.is_ascii_digit()).unwrap_or(d.len());
    let n: i64 = d[..i].parse().ok()?;
    let h = match d[i..].trim() {
        "" | "h" | "hr" | "hrs" | "hour" | "hours" => n,
        "m" | "min" | "mins" | "minutes" => (n + 59) / 60,
        "d" | "day" | "days" => n * 24,
        "w" | "week" | "weeks" => n * 24 * 7,
        _ => return None,
    };
    Some(h.clamp(1, 24 * 30))
}

/// Inbound text, tidied: no control characters, not too long.
fn tidy(text: &str) -> String {
    let t: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .take(MAX_IN)
        .collect();
    t.trim().to_string()
}

/// One inbound message: a link code, a command, or a reply to comment.
/// Answers what to say back.
fn one(srv: &Server, s: &mut Store, kind: Kind, m: &InMsg) -> Result<Option<String>> {
    // Platforms deliver again when they don't hear back in time.
    if !m.id.is_empty() {
        let fresh = s.conn().execute(
            "INSERT OR IGNORE INTO srv_tuyere_seen(kind, id, at) VALUES (?1, ?2, ?3)",
            params![kind.id(), m.id, now_ms()],
        )?;
        if fresh == 0 {
            return Ok(None);
        }
        s.conn().execute(
            "DELETE FROM srv_tuyere_seen WHERE at < ?1",
            [now_ms() - 7 * 86_400_000],
        )?;
    }
    let text = tidy(&m.text);
    let ident: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT id, account FROM srv_tuyere_identities WHERE kind = ?1 AND external = ?2",
            params![kind.id(), m.user],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // A link code.
    if let Some(code) = find_code(&text) {
        let found: Option<(String, i64)> = s
            .conn()
            .query_row(
                "SELECT account, expires_at FROM srv_tuyere_codes WHERE hash = ?1 AND kind = ?2",
                params![code_hash(&code), kind.id()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((account, expires)) = found.filter(|(_, e)| *e > now_ms()) else {
            // Answered only to people already linked; others get silence.
            return Ok(ident.map(|_| {
                "That code is wrong or has expired; ask Blastfurnace for a new one.".into()
            }));
        };
        let _ = expires;
        s.conn().execute(
            "DELETE FROM srv_tuyere_codes WHERE hash = ?1",
            [code_hash(&code)],
        )?;
        s.conn().execute(
            "INSERT INTO srv_tuyere_identities(id, account, kind, external, address, name, linked_at, last_inbound)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(kind, external) DO UPDATE SET account = excluded.account, address = excluded.address,
               name = excluded.name, linked_at = excluded.linked_at, last_inbound = excluded.last_inbound",
            params![new_id("ci"), account, kind.id(), m.user, m.address, crate::forge::clip(&m.name, 100), now_ms()],
        )?;
        let who = s.person(&account)?;
        db::audit(s, &account, "channel_linked", kind.id())?;
        return Ok(Some(format!(
            "Linked to @{} on {}. Nudges, reminders, digests and mentions will come here; reply to one to comment, or answer done, snooze 2h or not me. Say stop to unlink.",
            who.handle, srv.config.name
        )));
    }
    let Some((identity, account)) = ident else {
        // Strangers get nothing: the bot isn't a way to reach the team.
        return Ok(None);
    };
    s.conn().execute(
        "UPDATE srv_tuyere_identities SET last_inbound = ?2, address = CASE WHEN ?3 = '' THEN address ELSE ?3 END WHERE id = ?1",
        params![identity, now_ms(), m.address],
    )?;
    // A button: `done:ob_…` or `snooze:ob_…`.
    let (cmd, button_ob) = match m.button.as_deref().and_then(|b| b.split_once(':')) {
        Some(("done", ob)) => (Some(Command::Done), Some(ob)),
        Some(("snooze", ob)) => (Some(Command::Snooze(24)), Some(ob)),
        Some(("notme", ob)) => (Some(Command::NotMe), Some(ob)),
        Some(_) => return Ok(Some("That button has expired.".into())),
        None => (command(&text), None),
    };
    if cmd == Some(Command::Stop) {
        s.conn().execute(
            "DELETE FROM srv_tuyere_identities WHERE id = ?1",
            [&identity],
        )?;
        db::audit(s, &account, "channel_unlinked", kind.id())?;
        return Ok(Some(format!(
            "Unlinked. Nothing more from {} will come here.",
            srv.config.name
        )));
    }
    let ctx = context(s, kind, &identity, m, button_ob)?;
    if let Some(c) = cmd {
        if c == Command::Approve {
            return Ok(Some(format!(
                "Approvals aren't taken over {}; open Blastfurnace to approve.",
                kind.name()
            )));
        }
        // Only low-risk answers, and only to the person's own nudge.
        let Some(nudge) = ctx.as_ref().and_then(|c| c.nudge.clone()) else {
            return Ok(Some("That works as a reply to a nudge or reminder.".into()));
        };
        let (b, said) = match c {
            Command::Done => (json!({"done": true}), "Marked done.".to_string()),
            Command::NotMe => (
                json!({"not_me": true}),
                "Noted: not you. It won't come back to you.".to_string(),
            ),
            Command::Snooze(h) => (
                json!({"snooze_hours": h}),
                if h % 24 == 0 {
                    format!(
                        "Snoozed for {} day{}.",
                        h / 24,
                        if h == 24 { "" } else { "s" }
                    )
                } else {
                    format!("Snoozed for {h} hour{}.", if h == 1 { "" } else { "s" })
                },
            ),
            _ => unreachable!(),
        };
        crate::bellows::nudge_action(s, &account, &nudge, &b).map_err(|_| anyhow!("not found"))?;
        return Ok(Some(said));
    }
    if text.is_empty() {
        return Ok(None);
    }
    let Some(ctx) = ctx.filter(|c| c.post.is_some()) else {
        return Ok(Some(
            "Reply to a message from Blastfurnace to comment on its post.".into(),
        ));
    };
    let post = ctx.post.clone().unwrap_or_default();
    let space: String = match ctx.space.clone() {
        Some(sp) => sp,
        None => s
            .conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [&post], |r| {
                r.get(0)
            })?,
    };
    let (deleted, title): (bool, String) = s
        .conn()
        .query_row(
            "SELECT deleted != 0, title FROM posts WHERE id = ?1",
            [&post],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((true, String::new()));
    if deleted || s.role(&space, &account)?.is_none() {
        return Ok(Some(
            "That post is gone, or you're no longer in its space.".into(),
        ));
    }
    // @furnace signs the comment, so what holds the person holds it.
    if !crate::perms::can(s, &account, &space, "comment.create")? {
        return Ok(Some(
            "You can't comment in that space at the moment.".into(),
        ));
    }
    if s.role(&space, &srv.bot.account)?.is_none() {
        return Ok(Some(
            "I can't post in that space (@furnace isn't in it); reply in the app.".into(),
        ));
    }
    // The secret firewall, as for everything else that's posted.
    let body = match crate::guard::clean(s, &text) {
        Ok(b) => b,
        Err(e) => return Ok(Some(format!("Not posted: {e}"))),
    };
    let who = s.person(&account)?;
    let parent = ctx.comment.clone().filter(|c| {
        s.conn()
            .query_row(
                "SELECT 1 FROM comments WHERE id = ?1 AND post = ?2 AND deleted = 0",
                params![c, post],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    });
    let card = Card {
        kind: "channel_message".into(),
        title: format!("{} via {}", who.name, kind.name()),
        fields: vec![
            CardField {
                label: "Source".into(),
                value: kind.name().into(),
            },
            CardField {
                label: "From".into(),
                value: format!("@{}", who.handle),
            },
        ],
        actions: vec![],
    };
    srv.wf_apply(
        s,
        &space,
        Op::CommentCreate {
            comment: new_id("c"),
            post: post.clone(),
            parent,
            body,
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: Some(card),
        },
    )?;
    let _ = ctx.id;
    Ok(Some(format!(
        "Posted to “{}”.",
        crate::forge::clip(&title, 80)
    )))
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/channels", get(get_adapters))
        .route("/v1/admin/channels/{kind}", put(put_adapter))
        .route("/v1/channels/link", axum::routing::post(post_link))
        .route("/v1/channels/identities", get(get_identities))
        .route("/v1/channels/identities/{id}", delete(del_identity))
        .route("/v1/channels/prefs", get(get_prefs).put(put_prefs))
        .route("/v1/channels/receipts", get(get_receipts))
        .route("/v1/channels/hook/{kind}/{key}", get(hook).post(hook))
        .route("/v1/channels/sms/messages", axum::routing::post(send_sms))
}

// MARK: texts to and from apps

/// The texts in a provider's webhook, as butter-events-1 `text.received`
/// events: `{id, type, time, data: {id, from, to, body, channel}}`.
/// Delivery reports aren't texts and are left out.
pub fn text_events(kind: Kind, h: &Hook) -> Vec<Value> {
    let time = blastfurnace_proto::time::rfc3339_millis(now_ms()).unwrap_or_default();
    let ev = |id: String, from: String, to: String, body: String, channel: &str| {
        json!({"id": format!("blastfurnace-{id}"), "type": "text.received", "time": time,
            "data": {"id": id, "from": from, "to": to, "body": body, "channel": channel}})
    };
    let plus = |n: &str| match n {
        "" => String::new(),
        n => format!("+{}", n.trim_start_matches('+')),
    };
    match kind {
        Kind::Sms => {
            let f: Vec<(String, String)> =
                serde_urlencoded::from_bytes(&h.body).unwrap_or_default();
            let get = |k: &str| {
                f.iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("")
            };
            let body = match get("Body") {
                "" => get("ButtonText"),
                b => b,
            };
            let from = get("From");
            if from.is_empty() || body.is_empty() {
                return vec![];
            }
            let channel = if from.starts_with("rcs:") {
                "rcs"
            } else {
                "sms"
            };
            let id = match get("MessageSid") {
                "" => get("SmsSid"),
                s => s,
            };
            vec![ev(
                id.into(),
                plus(from.trim_start_matches("rcs:")),
                plus(get("To").trim_start_matches("rcs:")),
                body.into(),
                channel,
            )]
        }
        Kind::NttCpaas => {
            let v: Value = serde_json::from_slice(&h.body).unwrap_or_default();
            v["results"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r.get("status").is_none())
                .filter_map(|r| {
                    Some(ev(
                        sid(&r["messageId"]),
                        plus(r["from"].as_str()?),
                        plus(r["to"].as_str().unwrap_or("")),
                        r["text"].as_str()?.to_string(),
                        "sms",
                    ))
                })
                .collect()
        }
        _ => vec![],
    }
}

/// Standard Webhooks' `webhook-signature` for one delivery: `v1,` and the
/// Base64 HMAC-SHA256, keyed with the `whsec_` secret, of `id.ts.body`.
pub fn sign_event(secret: &str, id: &str, ts: i64, body: &str) -> Result<String> {
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap_or(secret))
        .context("bad events_secret")?;
    let mac = hmac256(&key, format!("{id}.{ts}.{body}").as_bytes());
    Ok(format!(
        "v1,{}",
        base64::engine::general_purpose::STANDARD.encode(mac)
    ))
}

/// Where texts may be handed on: https, or the two loopback addresses
/// (an app on this machine, such as the Syrup Blastfurnace is embedded in).
pub fn events_url_ok(u: &str) -> bool {
    let loopback = ["http://127.0.0.1", "http://[::1]"].iter().any(|p| {
        u.strip_prefix(p)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
    });
    let no_user = !u
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
        .contains('@');
    no_user && (u.starts_with("https://") || loopback)
}

/// How long to wait before try `n` (1, 2…) to hand texts on: 30 seconds,
/// then four times longer each time; after 8 tries (about a day and a
/// half in all) the texts are given up.
pub fn hand_on_wait(n: i64) -> Option<i64> {
    (n < 8).then(|| 30_000 * 4i64.pow(n as u32 - 1).min(4i64.pow(6)))
}

/// Hands on the texts that are due, each batch with the same event id
/// every try, so the app can drop repeats.
async fn hand_on_due(srv: &Shared) -> Result<()> {
    let now = now_ms();
    let due: Vec<(String, String, String, i64)> = srv.with_store(|s| {
        let mut q = s.conn().prepare(
            "SELECT id, kind, events, attempts FROM srv_sms_events WHERE next_at <= ?1 ORDER BY created_at LIMIT 20",
        )?;
        let v = q
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    for (id, kind, events, attempts) in due {
        let row = srv
            .with_store(|s| Kind::parse(&kind).map(|k| load(s, k)).transpose())?
            .flatten();
        let target = row.as_ref().and_then(|r| {
            let u = r.cfg["events_url"].as_str().filter(|u| !u.is_empty())?;
            let k = r.sec["events_secret"].as_str().filter(|k| !k.is_empty())?;
            Some((u.to_string(), k.to_string()))
        });
        let Some((url, secret)) = target else {
            // Handing on was switched off: nothing to deliver to.
            srv.with_store(|s| {
                s.conn()
                    .execute("DELETE FROM srv_sms_events WHERE id = ?1", [&id])?;
                Ok(())
            })?;
            continue;
        };
        let events: Value = serde_json::from_str(&events).unwrap_or(json!([]));
        let r = hand_on(&url, &secret, &id, events).await;
        srv.with_store(|s| {
            match (&r, hand_on_wait(attempts + 1)) {
                (Ok(()), _) => {
                    s.conn().execute("DELETE FROM srv_sms_events WHERE id = ?1", [&id])?;
                }
                (Err(e), Some(wait)) => {
                    s.conn().execute(
                        "UPDATE srv_sms_events SET attempts = attempts + 1, next_at = ?2, error = ?3 WHERE id = ?1",
                        params![id, now_ms() + wait, crate::forge::clip(&e.to_string(), 300)],
                    )?;
                }
                (Err(e), None) => {
                    crate::report!("tuyeres: gave up handing texts on ({id}): {e:#}");
                    s.conn().execute("DELETE FROM srv_sms_events WHERE id = ?1", [&id])?;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Posts texts to the app's `events_url` as one butter-events-1 batch,
/// signed like Standard Webhooks and with `Authorization: Bearer` too.
async fn hand_on(url: &str, secret: &str, id: &str, events: Value) -> Result<()> {
    let ts = now_ms() / 1000;
    let body = json!({"type": "butter.events", "hook": "blastfurnace-sms", "events": events,
        "note": "Texts that came in to Blastfurnace's SMS channel"})
    .to_string();
    let sig = sign_event(secret, id, ts, &body)?;
    crate::hosting::guard_url(url)?;
    let r = crate::hosting::fence(reqwest::Client::builder())
        .timeout(Duration::from_secs(10))
        .user_agent(AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .post(url)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {secret}"))
        .header("webhook-id", id)
        .header("webhook-timestamp", ts.to_string())
        .header("webhook-signature", sig)
        .body(body)
        .send()
        .await
        .map_err(|e| anyhow!("{}", e.without_url()))?;
    ensure!(r.status().is_success(), "the app answered {}", r.status());
    Ok(())
}

/// `POST /v1/channels/sms/messages`: a text from an app (Syrup), with a
/// server admin's integration token that has the `sms` scope.
#[derive(Debug, Deserialize)]
pub struct SmsSend {
    pub to: String,
    pub body: String,
    #[serde(default)]
    pub rcs: bool,
    #[serde(default)]
    pub buttons: Vec<String>,
    #[serde(default)]
    pub urgent: bool,
    /// Which of the channel's own numbers it leaves from (E.164).
    #[serde(default)]
    pub from: Option<String>,
    /// An RCS rich card: `{title?, body?, media?, actions?}`.
    #[serde(default)]
    pub card: Option<Value>,
    /// An RCS carousel: 2 to 10 cards, each `{title?, body, media, actions}`.
    #[serde(default)]
    pub cards: Option<Vec<Value>>,
    /// Which provider carries it (`twilio`, `vonage`, `plivo`, `aws_sms`,
    /// `solapi`, `ntt_cpaas`); left out, the server picks by the number.
    #[serde(default)]
    pub provider: Option<String>,
}

/// What sending one app text needs, worked out under the store's lock.
struct SmsPlan {
    adapter: Box<dyn ChannelAdapter>,
    out: Outgoing,
    provider: &'static str,
    channel: &'static str,
    parts: i64,
}

/// Whether a text is a request to get no more texts (`Some(true)`), to
/// get them again (`Some(false)`), or neither: the usual words in English
/// (as carriers in the US and Canada take them), Japanese and Korean, on
/// their own.
pub fn optout_word(body: &str) -> Option<bool> {
    let w: String = body
        .trim()
        .trim_end_matches(['.', '!', '。', '！'])
        .to_uppercase();
    match w.as_str() {
        "STOP" | "STOPALL" | "UNSUBSCRIBE" | "CANCEL" | "END" | "QUIT" | "OPTOUT" | "OPT OUT"
        | "REVOKE" | "停止" | "配信停止" | "送信停止" | "수신거부" | "수신 거부" => {
            Some(true)
        }
        "START" | "UNSTOP" | "再開" | "配信再開" | "수신동의" => Some(false),
        _ => None,
    }
}

/// Keeps the numbers that texted STOP (and forgets those that texted
/// START), from the texts in a webhook.
fn note_optouts(s: &Store, kind: Kind, events: &[Value]) -> Result<()> {
    for e in events {
        let (from, body) = (
            e["data"]["from"].as_str().unwrap_or(""),
            e["data"]["body"].as_str().unwrap_or(""),
        );
        if !e164(from) {
            continue;
        }
        match optout_word(body) {
            Some(true) => {
                s.conn().execute(
                    "INSERT INTO srv_sms_optouts(number, kind, word, at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(number) DO UPDATE SET kind = excluded.kind, word = excluded.word, at = excluded.at",
                    params![from, kind.id(), body.trim().chars().take(20).collect::<String>(), now_ms()],
                )?;
                db::audit(s, "server", "sms_opt_out", kind.id())?;
            }
            Some(false)
                if s.conn()
                    .execute("DELETE FROM srv_sms_optouts WHERE number = ?1", [from])?
                    > 0 =>
            {
                db::audit(s, "server", "sms_opt_in", kind.id())?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether a number texted STOP and hasn't texted START since.
pub fn opted_out(s: &Store, number: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT count(*) > 0 FROM srv_sms_optouts WHERE number = ?1",
        [number],
        |r| r.get(0),
    )?)
}

/// An E.164 number: `+`, then 8 to 15 digits, not starting with 0.
fn e164(n: &str) -> bool {
    n.strip_prefix('+').is_some_and(|d| {
        (8..=15).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) && !d.starts_with('0')
    })
}

/// Picks the provider for an app's text and checks every limit: nothing
/// to a number that texted STOP; NTT CPaaS for an urgent text to someone
/// who linked that number, within the cap; otherwise the provider asked
/// for or the best fit by country ([`pick_provider`]), only among those
/// the admin let apps send through (`api_send`).
fn plan_sms(srv: &Server, s: &Store, account: &str, b: &SmsSend) -> Result<SmsPlan> {
    ensure!(
        db::is_admin(s, account)?,
        "forbidden: only a server admin's token sends texts"
    );
    let to = b.to.trim().to_string();
    ensure!(
        e164(&to),
        "invalid: to is a number in E.164, such as +819012345678"
    );
    let n = b.body.chars().count();
    ensure!(
        (1..=1600).contains(&n),
        "invalid: body is 1 to 1600 characters"
    );
    ensure!(
        b.buttons.len() <= twilio::MAX_RCS_BUTTONS,
        "invalid: at most {} buttons",
        twilio::MAX_RCS_BUTTONS
    );
    let from = b
        .from
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(str::to_string);
    if let Some(f) = &from {
        ensure!(e164(f), "invalid: from is a number in E.164");
    }
    ensure!(
        !opted_out(s, &to)?,
        "forbidden: that number texted STOP; it gets no texts until it texts START"
    );
    let asked = match b
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        None => None,
        Some(p) => Some(
            Kind::parse(if p == "twilio" { "sms" } else { p })
                .filter(|k| Kind::TEXTS.contains(k))
                .with_context(|| {
                    format!(
                        "invalid: provider is one of {}",
                        Kind::TEXTS.map(|k| k.provider()).join(", ")
                    )
                })?,
        ),
    };
    let text = crate::guard::outbound(s, &b.body);
    let id = new_id("sm");
    let mut out = Outgoing {
        id: id.clone(),
        address: to.clone(),
        text: text.clone(),
        subject: "Blastfurnace".into(),
        ..Default::default()
    };
    if b.urgent && asked.is_none_or(|k| k == Kind::NttCpaas) {
        if let Some(row) = load(s, Kind::NttCpaas)?.filter(|r| r.enabled) {
            let opted_in: bool = s.conn().query_row(
                "SELECT count(*) > 0 FROM srv_tuyere_identities WHERE kind = 'ntt_cpaas' AND address = ?1",
                [&to],
                |r| r.get(0),
            )?;
            // NTT CPaaS sends from its one sender; another from goes by Twilio.
            let same_sender = from.as_deref().is_none_or(|f| {
                let sender = row.cfg["sender"].as_str().unwrap_or("");
                f == sender
                    || f.strip_prefix("+81")
                        .is_some_and(|d| format!("0{d}") == sender)
            });
            if opted_in && ntt::japanese(&to) && same_sender {
                ensure!(
                    n <= ntt::MAX_LEN,
                    "invalid: an urgent SMS is at most {} characters",
                    ntt::MAX_LEN
                );
                let parts = spend(s, &row.cfg, &id, &text)?;
                db::audit(s, account, "sms_send", "ntt_cpaas urgent")?;
                return Ok(SmsPlan {
                    adapter: row.adapter(srv),
                    out,
                    provider: "ntt_cpaas",
                    channel: "sms",
                    parts,
                });
            }
        }
    }
    let row = pick_provider(s, &to, asked)?.with_context(|| {
        if let Some(k) = asked {
            format!("not found: {} isn't set up to take texts from apps (an admin sets api_send on it, and opt_out: \"provider\" on Vonage, Plivo and SOLAPI), or doesn't send to that number", k.provider())
        } else if b.urgent {
            "not found: no way to text that number now: NTT CPaaS is off or the person hasn't opted in by texting their link code, and no provider takes texts from apps for that number (an admin sets api_send, and countries)".into()
        } else {
            "not found: no provider takes texts from apps for that number; an admin sets api_send on one (and countries, to choose by country; Vonage, Plivo and SOLAPI also need opt_out: \"provider\")".into()
        }
    })?;
    let kind = row.kind;
    if let Some(f) = &from {
        let sender = row.cfg["sender"].as_str().unwrap_or("");
        let own = row.cfg["from"].as_str() == Some(f.as_str())
            || row.cfg["numbers"]
                .as_array()
                .is_some_and(|a| a.iter().any(|n| n.as_str() == Some(f.as_str())))
            || (kind == Kind::NttCpaas
                && (f == sender
                    || f.strip_prefix("+81")
                        .is_some_and(|d| format!("0{d}") == sender)));
        ensure!(
            own,
            "invalid: from isn't one of the {} channel's numbers (its from, or numbers)",
            kind.id()
        );
        out.from = Some(f.clone());
    }
    let a = row.adapter(srv);
    let rcs = kind == Kind::Sms && b.rcs && a.caps().buttons;
    if b.card.is_some() || b.cards.is_some() {
        ensure!(
            rcs,
            "invalid: cards go by RCS: send rcs: true, through Twilio (the sms channel) with rcs set up"
        );
        ensure!(
            b.buttons.is_empty(),
            "invalid: give buttons as the card's actions"
        );
        out.rich = Some(twilio::rich_content(
            &text,
            b.card.as_ref(),
            b.cards.as_deref(),
        )?);
    } else if rcs {
        out.buttons = b
            .buttons
            .iter()
            .map(|l| l.trim().chars().take(25).collect::<String>())
            .filter(|l| !l.is_empty())
            .map(|l| (l.clone(), l))
            .collect();
    }
    ensure!(
        n <= a.caps().max_len,
        "invalid: {} takes at most {} characters",
        kind.provider(),
        a.caps().max_len
    );
    let parts = if kind == Kind::NttCpaas {
        spend(s, &row.cfg, &id, &text)?
    } else {
        ntt::parts(&text)
    };
    db::audit(s, account, "sms_send", kind.provider())?;
    Ok(SmsPlan {
        adapter: a,
        out,
        provider: kind.provider(),
        channel: if rcs { "rcs" } else { "sms" },
        parts,
    })
}

/// The provider for an app's text to `to`: the one asked for, or of the
/// channels that take texts from apps (`api_send`), the one whose
/// `countries` fit the number best; a channel without `countries` takes
/// any number. Ties go in [`Kind::TEXTS`] order, so Twilio first.
fn pick_provider(s: &Store, to: &str, asked: Option<Kind>) -> Result<Option<Row>> {
    let mut best: Option<(usize, Row)> = None;
    for k in Kind::TEXTS {
        if asked.is_some_and(|a| a != k) {
            continue;
        }
        let Some(row) =
            load(s, k)?.filter(|r| r.enabled && r.cfg["api_send"].as_bool() == Some(true))
        else {
            continue;
        };
        // Where this server never hears a STOP (Vonage, Plivo and SOLAPI
        // take no texts in here), only once the admin says the account
        // stops texts to those who reply STOP. Amazon keeps its own
        // opt-out list and refuses those numbers itself.
        if k.sends_only() && k != Kind::AwsSms && row.cfg["opt_out"].as_str() != Some("provider") {
            continue;
        }
        // These send to their own country only.
        let home = match k {
            Kind::NttCpaas => ntt::japanese(to),
            Kind::Solapi => solapi::domestic(to).is_some(),
            _ => true,
        };
        let Some(fit) = textsend::fit(&row.cfg, to).filter(|_| home) else {
            continue;
        };
        if best.as_ref().is_none_or(|(f, _)| fit > *f) {
            best = Some((fit, row));
        }
    }
    Ok(best.map(|(_, r)| r))
}

async fn send_sms(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<SmsSend>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let w = crate::integrations::writer(&srv, &h).await?;
    if w.kind != "integration" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: texts go out with an integration token that has the sms scope".into(),
        ));
    }
    w.need("sms")?;
    let (s2, account, wid) = (srv.clone(), w.account.clone(), w.id.clone());
    drop(w);
    let plan = blocking(move || {
        crate::integrations::rate_ok(&s2, &wid)?;
        s2.with_store(|s| plan_sms(&s2, s, &account, &b))
    })
    .await
    .map_err(|e| {
        if e.1.starts_with("over cap") {
            ApiError(StatusCode::TOO_MANY_REQUESTS, e.1)
        } else {
            e
        }
    })?;
    let sent = plan.adapter.send(&plan.out).await.map_err(|e| {
        let m = e.to_string();
        let code = if m.starts_with("forbidden:") {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::BAD_GATEWAY
        };
        ApiError(code, m.strip_prefix("retry: ").unwrap_or(&m).to_string())
    })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": plan.out.id,
            "provider_id": sent.platform_id,
            "status": "queued",
            "channel": plan.channel,
            "provider": plan.provider,
            "parts": plan.parts,
        })),
    ))
}

async fn admin(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = auth(srv, h).await?;
    let (s2, acct) = (srv.clone(), a.account.clone());
    if !blocking(move || s2.with_store(|s| db::is_admin(s, &acct))).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

async fn get_adapters(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| list_adapters(&s2, s))).await?,
    ))
}

async fn put_adapter(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(kind): Path<String>,
    Json(mut b): Json<Value>,
) -> ApiResult {
    let actor = admin(&srv, &h).await?;
    if !b.is_object() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: send an object".into(),
        ));
    }
    b["kind"] = json!(kind);
    Ok(Json(set_adapter(&srv, &actor, &b).await?))
}

#[derive(Deserialize)]
struct LinkB {
    kind: String,
}

async fn post_link(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| link_code(&s2, s, &a.account, &b.kind))).await?,
    ))
}

async fn get_identities(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| identities(s, &a.account))).await?,
    ))
}

async fn del_identity(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| unlink(s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

async fn get_prefs(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| prefs(s, &a.account))).await?,
    ))
}

async fn put_prefs(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_prefs(s, &a.account, &b))).await?,
    ))
}

#[derive(Deserialize)]
struct LimitQ {
    limit: Option<i64>,
}

async fn get_receipts(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<LimitQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| receipts(s, &a.account, q.limit.unwrap_or(50))))
            .await?,
    ))
}

fn reply(r: Resp) -> Response {
    (
        StatusCode::from_u16(r.status).unwrap_or(StatusCode::OK),
        [(axum::http::header::CONTENT_TYPE, r.content_type)],
        r.body,
    )
        .into_response()
}

fn refuse(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({"error": msg}))).into_response()
}

/// A platform calling in. Unauthenticated: the key in the path, the
/// platform's signature and the rate limits keep it honest.
async fn hook(
    State(srv): State<Shared>,
    Path((kind, key)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let Some(kind) = Kind::parse(&kind) else {
        return refuse(StatusCode::NOT_FOUND, "not found");
    };
    let row = match srv.with_store(|s| load(s, kind)) {
        Ok(Some(r)) if r.enabled && same(r.key.as_bytes(), key.as_bytes()) => r,
        _ => return refuse(StatusCode::NOT_FOUND, "not found"),
    };
    let per_minute = row.cfg["inbound_per_minute"].as_u64().unwrap_or(300) as u32;
    if !allow(kind.id(), per_minute) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "slow down");
    }
    let h = Hook {
        method: method.to_string(),
        url: format!(
            "{}{}",
            srv.config.public_url.trim_end_matches('/'),
            uri.path_and_query().map(|p| p.as_str()).unwrap_or("")
        ),
        headers: headers
            .iter()
            .filter_map(|(k, v)| {
                Some((
                    k.as_str().to_ascii_lowercase(),
                    v.to_str().ok()?.to_string(),
                ))
            })
            .collect(),
        query,
        body: body.to_vec(),
    };
    let a = row.adapter(&srv);
    if let Err(e) = a.verify(&h) {
        crate::report!("tuyeres: {} webhook refused: {e}", kind.id());
        return refuse(StatusCode::UNAUTHORIZED, "bad signature");
    }
    let got = match a.receive(&h) {
        Ok(r) => r,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    if let Some(r) = got.immediate.clone() {
        return reply(r);
    }
    // STOP and START, from anyone, whatever else happens to the text.
    if matches!(kind, Kind::Sms | Kind::NttCpaas) {
        let events = text_events(kind, &h);
        if let Err(e) = srv.with_store(|s| note_optouts(s, kind, &events)) {
            crate::report!("tuyeres: noting an opt-out: {e:#}");
        }
    }
    // Texts handed on to an app (Syrup), as they came.
    if row.inbound && matches!(kind, Kind::Sms | Kind::NttCpaas) {
        let url = row.cfg["events_url"].as_str().unwrap_or("");
        let events = text_events(kind, &h);
        if !url.is_empty() && !events.is_empty() {
            let saved = srv.with_store(|s| {
                s.conn().execute(
                    "INSERT INTO srv_sms_events(id, kind, events, next_at, created_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                    params![new_id("evt"), kind.id(), json!(events).to_string(), now_ms()],
                )?;
                Ok(())
            });
            match saved {
                Ok(()) => wake(),
                Err(e) => crate::report!("tuyeres: keeping texts to hand on: {e:#}"),
            }
        }
    }
    // The inbound kill switch: receipts still count, messages are dropped.
    let msgs = if row.inbound {
        got.messages.clone()
    } else {
        vec![]
    };
    let inline = a.caps().inbound == "interactions";
    let statuses = got.statuses.clone();
    let s2 = srv.clone();
    let answers = match tokio::task::spawn_blocking(move || {
        handle(&s2, kind, msgs, statuses, inline)
    })
    .await
    {
        Ok(Ok(a)) => a,
        _ => vec![],
    };
    reply(a.respond(&got, &answers))
}

#[cfg(test)]
mod tests {
    #[test]
    fn stop_and_start_words_are_known_in_three_languages() {
        for w in [
            "STOP",
            "stop",
            " Stop. ",
            "UNSUBSCRIBE",
            "停止",
            "配信停止",
            "수신거부",
        ] {
            assert_eq!(optout_word(w), Some(true), "{w}");
        }
        for w in ["START", "unstop", "再開"] {
            assert_eq!(optout_word(w), Some(false), "{w}");
        }
        for w in ["please stop by later", "stopping", "hello", ""] {
            assert_eq!(optout_word(w), None, "{w}");
        }
    }

    use super::*;

    #[test]
    fn where_and_when_texts_are_handed_on() {
        assert!(events_url_ok("https://syrup.example/events"));
        assert!(events_url_ok("http://127.0.0.1:8443/bf/events"));
        assert!(events_url_ok("http://[::1]:8443/x"));
        assert!(!events_url_ok("http://127.0.0.1.evil.example/x"));
        assert!(!events_url_ok("http://10.0.0.5/x"));
        assert!(!events_url_ok("http://localhost/x"));
        assert!(!events_url_ok("https://user@syrup.example/x"));
        assert_eq!(hand_on_wait(1), Some(30_000));
        assert_eq!(hand_on_wait(2), Some(120_000));
        assert_eq!(hand_on_wait(8), None);
        let total: i64 = (1..8).filter_map(hand_on_wait).sum();
        assert!(total < 3 * 86_400_000, "{total}");
    }

    #[test]
    fn texts_handed_on_to_an_app() {
        let h = Hook {
            body: b"MessageSid=SM1&From=rcs%3A%2B819012345678&To=%2B815012345678&Body=hello"
                .to_vec(),
            ..Default::default()
        };
        let e = text_events(Kind::Sms, &h);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["type"], "text.received");
        assert_eq!(
            e[0]["data"],
            json!({"id": "SM1", "from": "+819012345678", "to": "+815012345678", "body": "hello", "channel": "rcs"})
        );
        // A delivery report isn't a text.
        let st = Hook {
            body: b"MessageSid=SM1&MessageStatus=delivered".to_vec(),
            ..Default::default()
        };
        assert!(text_events(Kind::Sms, &st).is_empty());
        let n = Hook {
            body: json!({"results": [
                {"messageId": "m1", "status": {"groupName": "DELIVERED"}},
                {"messageId": "m2", "from": "819012345678", "to": "81312345678", "text": "OK"}
            ]})
            .to_string()
            .into_bytes(),
            ..Default::default()
        };
        let e = text_events(Kind::NttCpaas, &n);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["data"]["from"], "+819012345678");
        assert_eq!(e[0]["data"]["channel"], "sms");
        // Signed so a Standard Webhooks receiver accepts it.
        let secret = crate::t3code::new_webhook_secret();
        let sig = sign_event(&secret, "evt_1", 1_800_000_000, "{}").unwrap();
        crate::t3code::verify(&secret, "evt_1", "1800000000", b"{}", &sig, 1_800_000_010).unwrap();
        assert!(
            crate::t3code::verify(&secret, "evt_1", "1800000000", b"{ }", &sig, 1_800_000_010)
                .is_err()
        );
    }

    #[test]
    fn commands_and_durations() {
        assert_eq!(command("done"), Some(Command::Done));
        assert_eq!(command("Done!"), Some(Command::Done));
        assert_eq!(command("/done"), Some(Command::Done));
        assert_eq!(command("not me"), Some(Command::NotMe));
        assert_eq!(command("snooze 2h"), Some(Command::Snooze(2)));
        assert_eq!(command("snooze 2 hours"), Some(Command::Snooze(2)));
        assert_eq!(command("snooze 3d"), Some(Command::Snooze(72)));
        assert_eq!(command("snooze 30m"), Some(Command::Snooze(1)));
        assert_eq!(command("snooze"), Some(Command::Snooze(24)));
        assert_eq!(command("snooze forever"), None);
        assert_eq!(command("STOP"), Some(Command::Stop));
        assert_eq!(command("approve"), Some(Command::Approve));
        assert_eq!(command("done with the glaze, it looks good"), None);
    }

    #[test]
    fn codes_are_found_in_messages() {
        assert_eq!(find_code("/start BFQ7KM2XPAB"), None);
        assert_eq!(find_code("/start BF7KM2XPAB"), Some("BF7KM2XPAB".into()));
        assert_eq!(
            find_code("my code is bf7km2xpab."),
            Some("BF7KM2XPAB".into())
        );
        assert_eq!(find_code("BFF"), None);
        assert_eq!(code_hash("bf7km2xpab"), code_hash("BF7KM2XPAB"));
    }

    #[test]
    fn quiet_hours_end() {
        let p = crate::bellows::Person {
            level: 2,
            quiet_start: 22 * 60,
            quiet_end: 7 * 60,
            tz_offset: 0,
            digest_hour: 9,
        };
        let day = 86_400_000i64;
        let midnight = 1_800_000_000_000 - 1_800_000_000_000 % day;
        // 23:00 → 07:00 the next day.
        assert_eq!(
            quiet_end(&p, midnight + 23 * 3_600_000),
            midnight + day + 7 * 3_600_000
        );
        // 03:00 → 07:00 the same day.
        assert_eq!(
            quiet_end(&p, midnight + 3 * 3_600_000),
            midnight + 7 * 3_600_000
        );
    }

    #[test]
    fn rate_limits() {
        let k = format!("test:{}", new_id("x"));
        for _ in 0..3 {
            assert!(allow(&k, 3));
        }
        assert!(!allow(&k, 3));
    }

    #[test]
    fn queues_in_order_and_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("t.db"), &[5u8; 32]).unwrap();
        crate::db::migrate(&s).unwrap();
        for k in ["telegram", "line"] {
            s.conn()
                .execute(
                    "INSERT INTO srv_tuyere_adapters(kind, hook_key, updated_by, updated_at) VALUES (?1, 'k', 'a', 0)",
                    [k],
                )
                .unwrap();
        }
        for (id, k, at) in [("ci_t", "telegram", 1), ("ci_l", "line", 2)] {
            s.conn()
                .execute(
                    "INSERT INTO srv_tuyere_identities(id, account, kind, external, address, linked_at) VALUES (?1, 'a_aiko', ?2, 'x', 'x', ?3)",
                    params![id, k, at],
                )
                .unwrap();
        }
        // Quiet hours off; LINE first, then Telegram.
        crate::bellows::set_person(
            &s,
            "a_aiko",
            &json!({"quiet_start": "00:00", "quiet_end": "00:00"}),
        )
        .unwrap();
        set_prefs(&s, "a_aiko", &json!({"channels": ["line", "telegram"]})).unwrap();
        let d = Delivery {
            account: "a_aiko".into(),
            purpose: "nudge",
            text: format!("the key is ghp_{}", "q7Rk".repeat(9)),
            ..Default::default()
        };
        assert_eq!(engine(&s).queue(&s, &d).unwrap(), 1);
        let (id, kind, chain, text): (String, String, String, String) = s
            .conn()
            .query_row(
                "SELECT id, kind, chain, text FROM srv_tuyere_outbox",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(kind, "line");
        assert!(!text.contains("ghp_q7R"), "redacted on the way out: {text}");
        fail(
            &s,
            &id,
            "LINE refused",
            &serde_json::from_str::<Vec<String>>(&chain).unwrap(),
        )
        .unwrap();
        let (kind, from): (String, String) = s
            .conn()
            .query_row(
                "SELECT kind, fallback_from FROM srv_tuyere_outbox WHERE status = 'queued'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((kind.as_str(), from.as_str()), ("telegram", id.as_str()));
        // Not wanted: nothing queued. No fallback: one channel only.
        set_prefs(&s, "a_aiko", &json!({"kinds": {"nudges": false}})).unwrap();
        assert_eq!(engine(&s).queue(&s, &d).unwrap(), 0);
        set_prefs(
            &s,
            "a_aiko",
            &json!({"kinds": {"nudges": true}, "fallback": false}),
        )
        .unwrap();
        engine(&s).queue(&s, &d).unwrap();
        let chain: String = s
            .conn()
            .query_row(
                "SELECT chain FROM srv_tuyere_outbox ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(chain, "[]");
        // A receipt moves forward only, and a failure report falls back.
        s.conn()
            .execute(
                "UPDATE srv_tuyere_outbox SET status = 'sent', platform_id = 'p1' WHERE id = ?1",
                [&id],
            )
            .unwrap();
        let st = |status| StatusUpdate {
            platform_id: "p1".into(),
            status,
            reason: None,
        };
        apply_status(&s, Kind::Line, &st("read")).unwrap();
        apply_status(&s, Kind::Line, &st("delivered")).unwrap();
        let now: String = s
            .conn()
            .query_row(
                "SELECT status FROM srv_tuyere_outbox WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(now, "read");
        assert!(unlink(&s, "a_other", "ci_l").is_err());
        unlink(&s, "a_aiko", "line").unwrap();
    }

    #[test]
    fn tidy_drops_control_characters() {
        assert_eq!(tidy(" hi\u{0007}\nthere\u{202e} "), "hi\nthere\u{202e}");
        assert_eq!(tidy(&"x".repeat(5000)).len(), MAX_IN);
    }
}
