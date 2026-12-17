// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Weld (spec §15): a space of one company linked with a channel in another
//! company's Slack workspace, like Slack Connect across the two platforms.
//!
//! The Slack-facing end is a **gateway**: a server that holds a Slack app's
//! install in the Slack team and relays between Slack and the company's
//! server over signed server-to-server requests (§14.3). A company may be
//! its own gateway ("direct"). This module holds what both ends agree on:
//! the link states, the records they exchange, the invite code, the
//! verification code, the history limits and the card a Slack message
//! carries in a space.

use crate::{check_id, Card, CardField};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The card kind on a post or comment that came through a weld.
pub const CARD_KIND: &str = "weld_message";
/// The only card actions a `weld_message` card may carry.
pub const CARD_ACTIONS: &[&str] = &["react"];
/// Slack's free plan hides messages older than this many days; a weld
/// never shows the other company's messages beyond it on such a workspace.
pub const FREE_HISTORY_DAYS: u32 = 90;
/// The default retention of the other company's messages in a welded space.
pub const DEFAULT_RETENTION_DAYS: u32 = 365;
/// The longest retention a link may set.
pub const MAX_RETENTION_DAYS: u32 = 3650;
/// An invite code is good for this long unless the inviter says otherwise…
pub const INVITE_DAYS: i64 = 7;
/// …and never longer than this.
pub const MAX_INVITE_DAYS: i64 = 30;
/// How long a gateway may queue a message for a company it can't reach.
pub const QUEUE_HOURS: i64 = 24;
/// Messages in one delivery from a gateway.
pub const MAX_BATCH: usize = 100;
/// The gateway id a company uses when it is its own gateway.
pub const DIRECT: &str = "direct";
const DAY_MS: i64 = 24 * 3600 * 1000;

/// A link id: `wl_` and 24 hex digits.
pub fn valid_link_id(id: &str) -> bool {
    id.len() == 27
        && id.starts_with("wl_")
        && id[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The states of a link, on both ends.
pub const STATES: &[&str] = &[
    "invited",
    "pending",
    "active",
    "declined",
    "disconnected",
    "expired",
];

/// A one-time invite code the company's admin gives the Slack admin:
/// `weld-` and three groups of four letters or digits (no 0, 1, I, O).
pub fn new_code() -> String {
    use rand::Rng;
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut r = rand::thread_rng();
    let g = |r: &mut rand::rngs::ThreadRng| -> String {
        (0..4).map(|_| A[r.gen_range(0..A.len())] as char).collect()
    };
    format!("weld-{}-{}-{}", g(&mut r), g(&mut r), g(&mut r))
}

/// What a gateway keeps of an invite code: SHA-256 of the code, upper-cased
/// and without spaces, in hex. The code itself travels only between people.
pub fn code_hash(code: &str) -> String {
    let norm: String = code
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase();
    hex::encode(Sha256::digest(format!("blastfurnace-weld-code-v1\0{norm}")))
}

/// Whether text looks like an invite code (so a gateway answers a slash
/// command helpfully).
pub fn looks_like_code(t: &str) -> bool {
    let t = t.trim();
    t.len() == 19
        && t.to_ascii_lowercase().starts_with("weld-")
        && t[5..]
            .split('-')
            .all(|g| g.len() == 4 && g.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The code both admins can compare: over the link id, the company's
/// federation key, the gateway's (empty when direct), the Slack team and
/// channel. Three groups of four digits, like federation's (§14.5).
pub fn verification_code(
    link: &str,
    company_key: &str,
    gateway_key: &str,
    team: &str,
    channel: &str,
) -> String {
    let mut h = Sha256::new();
    for part in [
        b"blastfurnace-weld-verify-v1".as_slice(),
        link.as_bytes(),
        company_key.as_bytes(),
        gateway_key.as_bytes(),
        team.as_bytes(),
        channel.as_bytes(),
    ] {
        h.update(part);
        h.update([0u8]);
    }
    let d = h.finalize();
    (0..3)
        .map(|i| {
            let n = u32::from_be_bytes([0, d[i * 3], d[i * 3 + 1], d[i * 3 + 2]]) % 10_000;
            format!("{n:04}")
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// A Slack workspace's plan as far as history goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    /// Slack's free plan: 90 days of history.
    Free,
    /// A paid plan.
    Paid,
    /// The API didn't say; treated as free.
    #[default]
    Unknown,
}

impl Plan {
    /// From `team.info`'s `plan` where Slack sends one: empty or `free` is
    /// the free plan; anything else is paid; absent is unknown.
    pub fn from_slack(plan: Option<&str>) -> Self {
        match plan.map(str::trim) {
            None => Plan::Unknown,
            Some("" | "free") => Plan::Free,
            Some(_) => Plan::Paid,
        }
    }

    pub fn limited(self) -> bool {
        self != Plan::Paid
    }
}

/// How long the other company's messages stay in the space: the link's
/// retention, and never past Slack's free history on a free (or unknown)
/// plan.
pub fn keep_days(retention_days: u32, plan: Plan) -> u32 {
    let r = retention_days.clamp(1, MAX_RETENTION_DAYS);
    if plan.limited() {
        r.min(FREE_HISTORY_DAYS)
    } else {
        r
    }
}

/// The oldest Slack message time (ms) a space may show.
pub fn cutoff_ms(retention_days: u32, plan: Plan, now: i64) -> i64 {
    now - keep_days(retention_days, plan) as i64 * DAY_MS
}

/// A Slack `ts` (`"1700000000.000100"`) as milliseconds.
pub fn ts_ms(ts: &str) -> Option<i64> {
    let (s, frac) = ts.split_once('.').unwrap_or((ts, "0"));
    let s: i64 = s.parse().ok()?;
    let f: i64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    Some(s * 1000 + f)
}

/// A company registers an invite with its gateway (`POST
/// /v1/weld/gateway/invites`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Invite {
    pub v: u32,
    /// The link id, the same on both ends.
    pub id: String,
    /// The company's federation domain.
    pub company: String,
    /// The company's name as its admin gave it.
    pub company_name: String,
    pub space_name: String,
    /// [`code_hash`] of the invite code.
    pub code_hash: String,
    pub retention_days: u32,
    pub created_at: i64,
    pub expires_at: i64,
}

impl Invite {
    pub fn check(&self, now: i64) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown weld invite version");
        ensure!(valid_link_id(&self.id), "invalid: bad link id");
        ensure!(
            !self.company_name.trim().is_empty() && self.company_name.len() <= 120,
            "invalid: bad company name"
        );
        ensure!(
            !self.space_name.trim().is_empty() && self.space_name.len() <= crate::MAX_TITLE,
            "invalid: bad space name"
        );
        ensure!(
            self.code_hash.len() == 64 && self.code_hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid: bad code hash"
        );
        ensure!(
            (1..=MAX_RETENTION_DAYS).contains(&self.retention_days),
            "invalid: retention_days is 1 to {MAX_RETENTION_DAYS}"
        );
        ensure!(self.expires_at > now, "forbidden: the invite has expired");
        ensure!(
            self.expires_at <= now + MAX_INVITE_DAYS * DAY_MS + 60_000
                && self.created_at <= now + 300_000,
            "invalid: the invite's dates are out of range"
        );
        Ok(())
    }
}

/// The Slack side's approval, from the gateway to the company (`POST
/// /v1/weld/company/approve`): who and where.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    pub link: String,
    /// The Slack team id (`T…`), as Slack's API answered the gateway.
    pub team: String,
    pub team_name: String,
    /// The workspace's address, such as `acme.slack.com`.
    #[serde(default)]
    pub team_domain: String,
    pub channel: String,
    pub channel_name: String,
    /// The Slack admin who approved, by name.
    pub approved_by: String,
    #[serde(default)]
    pub plan: Plan,
    /// The product name the gateway labels messages with ("via …").
    pub product: String,
}

impl Approval {
    pub fn check(&self) -> Result<()> {
        ensure!(valid_link_id(&self.link), "invalid: bad link id");
        let id = |s: &str| {
            !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric())
        };
        ensure!(
            id(&self.team) && id(&self.channel),
            "invalid: bad Slack ids"
        );
        for (n, v) in [
            ("team_name", &self.team_name),
            ("channel_name", &self.channel_name),
            ("approved_by", &self.approved_by),
            ("product", &self.product),
        ] {
            ensure!(!v.trim().is_empty() && v.len() <= 120, "invalid: bad {n}");
        }
        ensure!(self.team_domain.len() <= 200, "invalid: bad team_domain");
        Ok(())
    }
}

/// One thing that happened in the Slack channel, from the gateway to the
/// company (`POST /v1/weld/company/messages {link, messages}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Inbound {
    /// A new message: a post, or with `thread_ts` a comment on the post its
    /// thread's first message became.
    Message {
        ts: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_ts: Option<String>,
        /// The Slack user (`U…`), or empty for another app.
        #[serde(default)]
        user: String,
        /// Their display name.
        name: String,
        /// The text as Markdown.
        text: String,
        #[serde(default)]
        permalink: String,
    },
    Edit {
        ts: String,
        #[serde(default)]
        user: String,
        name: String,
        text: String,
    },
    Delete {
        ts: String,
    },
    Reaction {
        ts: String,
        user: String,
        /// The emoji itself (👍), only from a small common set.
        emoji: String,
        on: bool,
    },
}

impl Inbound {
    pub fn ts(&self) -> &str {
        match self {
            Inbound::Message { ts, .. }
            | Inbound::Edit { ts, .. }
            | Inbound::Delete { ts }
            | Inbound::Reaction { ts, .. } => ts,
        }
    }

    pub fn check(&self) -> Result<()> {
        ensure!(ts_ms(self.ts()).is_some(), "invalid: bad ts");
        match self {
            Inbound::Message {
                name,
                text,
                thread_ts,
                permalink,
                ..
            } => {
                ensure!(
                    name.len() <= 200 && text.len() <= 60_000,
                    "invalid: too long"
                );
                ensure!(
                    thread_ts.as_deref().is_none_or(|t| ts_ms(t).is_some()),
                    "invalid: bad thread_ts"
                );
                ensure!(
                    permalink.is_empty() || permalink.starts_with("https://"),
                    "invalid: bad permalink"
                );
            }
            Inbound::Edit { name, text, .. } => {
                ensure!(
                    name.len() <= 200 && text.len() <= 60_000,
                    "invalid: too long"
                )
            }
            Inbound::Reaction { emoji, .. } => {
                ensure!(emoji.chars().count() <= 4, "invalid: bad emoji")
            }
            Inbound::Delete { .. } => {}
        }
        Ok(())
    }
}

/// What a company asks its gateway to do in the channel (`POST
/// /v1/weld/gateway/send`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Outbound {
    /// Post a message (in a thread with `thread_ts`); answers `{ts}`.
    Post {
        link: String,
        /// The writer's name; the gateway adds the company and "via".
        name: String,
        /// Slack mrkdwn.
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_ts: Option<String>,
    },
    Edit {
        link: String,
        ts: String,
        name: String,
        text: String,
    },
    Delete {
        link: String,
        ts: String,
    },
}

impl Outbound {
    pub fn link(&self) -> &str {
        match self {
            Outbound::Post { link, .. }
            | Outbound::Edit { link, .. }
            | Outbound::Delete { link, .. } => link,
        }
    }
}

/// How a message from the company's side reads in Slack: the gateway's
/// app sends it, never under the writer's name or face, with a first line
/// naming the writer, their company and the product.
pub fn label(name: &str, company: &str, product: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !matches!(c, '*' | '_' | '~' | '`' | '<' | '>' | '\n' | '\r'))
            .take(80)
            .collect()
    };
    format!(
        "*{}* · {} · _via {}_",
        clean(name),
        clean(company),
        clean(product)
    )
}

/// The card a Slack message carries in the space.
pub struct CardInfo<'a> {
    pub name: &'a str,
    pub workspace: &'a str,
    pub channel_name: &'a str,
    pub permalink: &'a str,
}

fn cut(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut i = n;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    format!("{}…", &s[..i])
}

pub fn card(c: &CardInfo) -> Card {
    let mut fields = vec![
        CardField {
            label: "Source".into(),
            value: "Slack".into(),
        },
        CardField {
            label: "Workspace".into(),
            value: cut(c.workspace, 120),
        },
        CardField {
            label: "Channel".into(),
            value: cut(&format!("#{}", c.channel_name), 120),
        },
        CardField {
            label: "From".into(),
            value: cut(&format!("{} ({})", c.name, c.workspace), 200),
        },
    ];
    if c.permalink.starts_with("https://") {
        fields.push(CardField {
            label: "Link".into(),
            value: cut(c.permalink, 490),
        });
    }
    Card {
        kind: CARD_KIND.into(),
        title: cut(&format!("{} in #{} (Slack)", c.name, c.channel_name), 190),
        fields,
        actions: vec![],
    }
}

/// A `weld_message` card may carry only [`CARD_ACTIONS`].
pub fn check_card(c: &Card) -> Result<()> {
    if c.kind != CARD_KIND {
        return Ok(());
    }
    for a in &c.actions {
        ensure!(
            CARD_ACTIONS.contains(&a.action.as_str()),
            "card: a weld_message card can't run `{}`",
            a.action
        );
    }
    Ok(())
}

/// Ids in records from a peer.
pub fn check_ids(ids: &[&str]) -> Result<()> {
    for i in ids {
        check_id(i)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_limits() {
        let c = new_code();
        assert!(looks_like_code(&c), "{c}");
        assert_eq!(code_hash(&c), code_hash(&format!(" {} ", c.to_lowercase())));
        assert_ne!(code_hash(&c), code_hash(&new_code()));
        assert!(valid_link_id("wl_0123456789abcdef01234567"));
        assert!(!valid_link_id("fl_0123456789abcdef01234567"));
        let v = verification_code("wl_1", "k1", "k2", "T1", "C1");
        assert_eq!(v.len(), 14);
        assert_ne!(v, verification_code("wl_1", "k1", "k2", "T1", "C2"));
        assert_eq!(keep_days(365, Plan::Free), 90);
        assert_eq!(keep_days(365, Plan::Unknown), 90);
        assert_eq!(keep_days(365, Plan::Paid), 365);
        assert_eq!(keep_days(30, Plan::Free), 30);
        assert_eq!(Plan::from_slack(Some("")), Plan::Free);
        assert_eq!(Plan::from_slack(Some("std")), Plan::Paid);
        assert_eq!(Plan::from_slack(None), Plan::Unknown);
        assert_eq!(ts_ms("1700000000.000100"), Some(1_700_000_000_000));
        assert_eq!(ts_ms("1700000000.5"), Some(1_700_000_000_500));
        assert_eq!(ts_ms("x"), None);
        assert_eq!(
            label("*Aiko*", "Beta <Corp>", "Blastfurnace"),
            "*Aiko* · Beta Corp · _via Blastfurnace_"
        );
    }

    #[test]
    fn cards_are_badged() {
        let c = card(&CardInfo {
            name: "Mia",
            workspace: "Acme",
            channel_name: "launch",
            permalink: "https://acme.slack.com/archives/C1/p1",
        });
        c.validate().unwrap();
        check_card(&c).unwrap();
        assert_eq!(c.kind, "weld_message");
        assert_eq!(c.fields[0].value, "Slack");
        assert_eq!(c.fields[3].value, "Mia (Acme)");
        let mut bad = c.clone();
        bad.actions.push(crate::CardAction {
            id: "x".into(),
            label: "x".into(),
            action: "resolve".into(),
            params: serde_json::Value::Null,
        });
        assert!(check_card(&bad).is_err());
        let m: Inbound = serde_json::from_value(serde_json::json!(
            {"kind": "message", "ts": "1.0", "name": "Mia", "text": "hi"}))
        .unwrap();
        m.check().unwrap();
    }
}
