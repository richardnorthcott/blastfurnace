// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Reduce noise (feature `noise`): one classification, used by the server
//! (push wake-ups, deliveries to messaging apps and email, the daily "what
//! you missed") and by every client (Needs you, agent reports, feed rows),
//! so a person's setting works the same everywhere, offline too.
//!
//! A person picks a level:
//!
//! - `all`: everything, as before.
//! - `less`: agents show their results but fold their progress
//!   (`agents: results`), bots fold into the digest (`bots: digest`),
//!   reactions fold (`reactions: false`). Each can be set on its own.
//! - `essential`: only [`is_essential`] things: direct mentions by a person
//!   or an agent, work given to you, approvals and reviews waiting on you,
//!   failures of runs you asked for, SLA breaches, and your own reminders.
//!
//! `until` (ms) makes a level last until then; after it, the level before
//! comes back ([`Settings::effective`]). `threads_i_follow_only` hides what
//! happens in threads you don't follow (essential things still show).
//! Rules per source ([`Settings::rules`]: an agent, bot, person or workflow)
//! mute it, fold it into the digest, or keep only an agent's results.
//!
//! Essential things always show, whatever the level or rules say.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How much reaches you.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    All,
    Less,
    Essential,
}

/// What agents' work shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agents {
    /// Progress and results.
    All,
    /// Results; progress folds.
    Results,
    /// Only failures of your runs.
    Failures,
}

/// What bots' posts do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bots {
    All,
    /// Fold into the daily digest.
    Digest,
    Off,
}

/// A rule for one source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceAction {
    /// Nothing from it, except essential things.
    Mute,
    /// Into the digest: folded in the feed, never a notification.
    Digest,
    /// An agent's results only; its progress folds.
    ResultsOnly,
}

impl SourceAction {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(s.into())).ok()
    }
}

/// What the person chose, without `until`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Choice {
    #[serde(default)]
    pub level: Level,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Agents>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bots: Option<Bots>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub threads_i_follow_only: bool,
}

/// A person's noise settings, as the server keeps them and every device
/// syncs them (meta `noise`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Settings {
    #[serde(flatten)]
    pub choice: Choice,
    /// When `choice` ends (ms); then `previous` is back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    /// The choice before a timed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Choice>,
    /// Per source (an account id, or a workflow id `wf_…`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, SourceAction>,
}

/// The settings in force at one moment, with the level's defaults filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Effective {
    pub level: Level,
    pub agents: Agents,
    pub bots: Bots,
    pub reactions: bool,
    pub threads_i_follow_only: bool,
}

impl Default for Effective {
    fn default() -> Self {
        Choice::default().effective()
    }
}

impl Choice {
    pub fn effective(&self) -> Effective {
        let (agents, bots, reactions) = match self.level {
            Level::All => (Agents::All, Bots::All, true),
            Level::Less => (Agents::Results, Bots::Digest, false),
            // Essential keeps only essential things: nothing to choose.
            Level::Essential => {
                return Effective {
                    level: Level::Essential,
                    agents: Agents::Failures,
                    bots: Bots::Off,
                    reactions: false,
                    threads_i_follow_only: self.threads_i_follow_only,
                }
            }
        };
        Effective {
            level: self.level,
            agents: self.agents.unwrap_or(agents),
            bots: self.bots.unwrap_or(bots),
            reactions: self.reactions.unwrap_or(reactions),
            threads_i_follow_only: self.threads_i_follow_only,
        }
    }
}

impl Settings {
    /// Whether a timed choice has ended at `now`.
    pub fn expired(&self, now: i64) -> bool {
        self.until.is_some_and(|u| now >= u)
    }

    /// The choice in force at `now`.
    pub fn choice_at(&self, now: i64) -> Choice {
        if self.expired(now) {
            self.previous.clone().unwrap_or_default()
        } else {
            self.choice.clone()
        }
    }

    pub fn effective(&self, now: i64) -> Effective {
        self.choice_at(now).effective()
    }

    /// Nothing changes anything: level all, no overrides, no rules.
    pub fn is_quiet_free(&self, now: i64) -> bool {
        self.rules.is_empty() && self.effective(now) == Effective::default()
    }
}

/// Who wrote something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Person,
    Agent,
    /// @furnace, bot apps, integrations, connectors and space hooks.
    Bot,
}

/// What kind of thing it is, for you.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    /// Someone mentioned you by your handle.
    Mention,
    /// @here, @channel, @everyone or a group you're in.
    GroupMention,
    /// One of your keywords.
    Keyword,
    /// A reply to you, or an answer on your post.
    Reply,
    /// A task given to you.
    Assigned,
    /// A run waiting for your approval.
    Approval,
    /// A finished run waiting for your review.
    Review,
    /// A run you asked for failed.
    RunFailed,
    /// A run finished (yours, or the result of one).
    RunResult,
    /// An agent at work: progress, steps, comments while it runs.
    AgentProgress,
    /// A bot's post or comment, or a Bellows nudge.
    BotPost,
    /// A digest (Bellows, a bot's daily summary).
    BotDigest,
    /// A reaction.
    Reaction,
    /// A missed SLA target on a ticket you own.
    SlaBreach,
    /// A reminder you set.
    Reminder,
    /// Anything else in a thread.
    Activity,
}

/// One thing to classify.
#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    pub signal: Signal,
    pub source: Source,
    /// The account that wrote it, for per-source rules.
    pub author: Option<&'a str>,
    /// The workflow that wrote it, when the server knows.
    pub workflow: Option<&'a str>,
    /// You follow the thread (or take part in it).
    pub followed: bool,
}

/// How an item folds away in a feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fold {
    AgentProgress,
    Bot,
    Reaction,
}

/// What to do with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Show it; it may notify.
    Show,
    /// Show it folded in feeds; never notify; in the digest.
    Fold(Fold),
    /// Leave it out; never notify; in the digest.
    Hide,
}

impl Verdict {
    /// Whether it may raise Needs you, a push or an email.
    pub fn notifies(self) -> bool {
        self == Verdict::Show
    }

    /// The feed row marker: `{hide: true}` or `{fold: kind}`; none to show.
    pub fn mark(self) -> Option<Mark> {
        match self {
            Verdict::Show => None,
            Verdict::Fold(f) => Some(Mark {
                hide: false,
                fold: Some(f),
            }),
            Verdict::Hide => Some(Mark {
                hide: true,
                fold: None,
            }),
        }
    }
}

/// The marker on a feed row (`noise` on a post card).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold: Option<Fold>,
}

/// Whether an item always shows: mentions of you by a person or agent,
/// work given to you, approvals and reviews waiting on you, failures of
/// your runs, SLA breaches and your own reminders.
pub fn is_essential(signal: Signal, source: Source) -> bool {
    match signal {
        Signal::Mention => source != Source::Bot,
        Signal::Assigned
        | Signal::Approval
        | Signal::Review
        | Signal::RunFailed
        | Signal::SlaBreach
        | Signal::Reminder => true,
        _ => false,
    }
}

fn by_bots(bots: Bots) -> Verdict {
    match bots {
        Bots::All => Verdict::Show,
        Bots::Digest => Verdict::Fold(Fold::Bot),
        Bots::Off => Verdict::Hide,
    }
}

fn by_agents(agents: Agents, signal: Signal) -> Verdict {
    match (agents, signal) {
        (Agents::All, _) => Verdict::Show,
        (Agents::Results, Signal::RunResult) => Verdict::Show,
        (Agents::Failures, Signal::RunResult) => Verdict::Hide,
        _ => Verdict::Fold(Fold::AgentProgress),
    }
}

/// The one classification: what an item does under these settings.
pub fn classify(settings: &Settings, now: i64, item: &Item) -> Verdict {
    classify_with(&settings.effective(now), &settings.rules, item)
}

/// As [`classify`], with the effective settings worked out already.
pub fn classify_with(
    eff: &Effective,
    rules: &BTreeMap<String, SourceAction>,
    item: &Item,
) -> Verdict {
    if is_essential(item.signal, item.source) {
        return Verdict::Show;
    }
    let rule = item
        .workflow
        .and_then(|w| rules.get(w))
        .or_else(|| item.author.and_then(|a| rules.get(a)));
    match rule {
        Some(SourceAction::Mute) => return Verdict::Hide,
        Some(SourceAction::Digest) => {
            return match item.source {
                Source::Bot => Verdict::Fold(Fold::Bot),
                Source::Agent => Verdict::Fold(Fold::AgentProgress),
                Source::Person => Verdict::Hide,
            }
        }
        Some(SourceAction::ResultsOnly) if item.source == Source::Agent => {
            if item.signal != Signal::RunResult {
                return Verdict::Fold(Fold::AgentProgress);
            }
        }
        _ => {}
    }
    if eff.level == Level::Essential {
        return Verdict::Hide;
    }
    if eff.threads_i_follow_only && !item.followed {
        return Verdict::Hide;
    }
    match item.signal {
        Signal::Reaction => {
            if eff.reactions {
                Verdict::Show
            } else {
                Verdict::Fold(Fold::Reaction)
            }
        }
        Signal::BotDigest => {
            if eff.bots == Bots::Off {
                Verdict::Hide
            } else {
                Verdict::Show
            }
        }
        Signal::BotPost => by_bots(eff.bots),
        Signal::AgentProgress | Signal::RunResult => by_agents(eff.agents, item.signal),
        _ => match item.source {
            Source::Bot => by_bots(eff.bots),
            Source::Agent => by_agents(eff.agents, Signal::AgentProgress),
            Source::Person => Verdict::Show,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(signal: Signal, source: Source) -> Item<'static> {
        Item {
            signal,
            source,
            author: Some("a_x"),
            workflow: None,
            followed: true,
        }
    }

    fn set(level: Level) -> Settings {
        Settings {
            choice: Choice {
                level,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn levels() {
        let all = set(Level::All);
        let less = set(Level::Less);
        let ess = set(Level::Essential);
        let v = |s: &Settings, sig, src| classify(s, 0, &item(sig, src));
        for sig in [Signal::Reaction, Signal::BotPost, Signal::AgentProgress] {
            assert_eq!(v(&all, sig, Source::Bot), Verdict::Show);
        }
        assert_eq!(
            v(&less, Signal::AgentProgress, Source::Agent),
            Verdict::Fold(Fold::AgentProgress)
        );
        assert_eq!(v(&less, Signal::RunResult, Source::Agent), Verdict::Show);
        assert_eq!(
            v(&less, Signal::BotPost, Source::Bot),
            Verdict::Fold(Fold::Bot)
        );
        assert_eq!(
            v(&less, Signal::Reaction, Source::Person),
            Verdict::Fold(Fold::Reaction)
        );
        assert_eq!(v(&less, Signal::Reply, Source::Person), Verdict::Show);
        // Essential keeps only essential things.
        for sig in [
            Signal::Mention,
            Signal::Assigned,
            Signal::Approval,
            Signal::Review,
            Signal::RunFailed,
            Signal::SlaBreach,
        ] {
            assert_eq!(v(&ess, sig, Source::Person), Verdict::Show, "{sig:?}");
        }
        for sig in [
            Signal::Reply,
            Signal::GroupMention,
            Signal::Keyword,
            Signal::RunResult,
            Signal::Activity,
        ] {
            assert_eq!(v(&ess, sig, Source::Person), Verdict::Hide, "{sig:?}");
        }
        // A bot's mention is a bot's post, not a person's mention.
        assert_eq!(v(&ess, Signal::Mention, Source::Bot), Verdict::Hide);
        // At less, it folds with the other bots' posts.
        assert_eq!(
            v(&less, Signal::Mention, Source::Bot),
            Verdict::Fold(Fold::Bot)
        );
    }

    #[test]
    fn overrides_until_and_rules() {
        let mut s = set(Level::Less);
        s.choice.bots = Some(Bots::Off);
        s.choice.reactions = Some(true);
        assert_eq!(
            classify(&s, 0, &item(Signal::BotPost, Source::Bot)),
            Verdict::Hide
        );
        assert_eq!(
            classify(&s, 0, &item(Signal::Reaction, Source::Person)),
            Verdict::Show
        );
        // Timed: back to the choice before.
        let mut t = set(Level::Essential);
        t.until = Some(100);
        t.previous = Some(Choice::default());
        assert_eq!(t.effective(99).level, Level::Essential);
        assert_eq!(t.effective(100).level, Level::All);
        // Rules: per source.
        let mut r = set(Level::All);
        r.rules.insert("a_x".into(), SourceAction::Mute);
        assert_eq!(
            classify(&r, 0, &item(Signal::Activity, Source::Person)),
            Verdict::Hide
        );
        assert_eq!(
            classify(&r, 0, &item(Signal::Mention, Source::Person)),
            Verdict::Show
        );
        r.rules.insert("a_x".into(), SourceAction::ResultsOnly);
        assert_eq!(
            classify(&r, 0, &item(Signal::AgentProgress, Source::Agent)),
            Verdict::Fold(Fold::AgentProgress)
        );
        assert_eq!(
            classify(&r, 0, &item(Signal::RunResult, Source::Agent)),
            Verdict::Show
        );
        // Follow only.
        let mut f = set(Level::All);
        f.choice.threads_i_follow_only = true;
        let mut i = item(Signal::Activity, Source::Person);
        i.followed = false;
        assert_eq!(classify(&f, 0, &i), Verdict::Hide);
        i.signal = Signal::Assigned;
        assert_eq!(classify(&f, 0, &i), Verdict::Show);
        // Round trip, as stored.
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j["level"], "less");
        assert_eq!(serde_json::from_value::<Settings>(j).unwrap(), s);
    }
}
