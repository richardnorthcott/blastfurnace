// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Reduce noise (feature `noise`) on this replica: the person's settings
//! as synced from the server (meta `noise`), which accounts are bots (meta
//! `noise_bots`, plus @furnace), and the marks on feed rows. The rules
//! themselves are `blastfurnace_proto::noise`, shared with the server.

use crate::query::PostCard;
use crate::Store;
use anyhow::Result;
use blastfurnace_proto::noise::{self, Effective, Item, Mark, Settings, Signal, Source, Verdict};
use rusqlite::OptionalExtension;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Meta key of the person's noise settings, as the server sent them.
pub const NOISE_KEY: &str = "noise";
/// Meta key of the accounts that are bots (a JSON list of ids).
pub const NOISE_BOTS_KEY: &str = "noise_bots";

/// Everything a read needs to classify, loaded once.
pub struct Noise {
    pub eff: Effective,
    pub rules: BTreeMap<String, noise::SourceAction>,
    bots: HashSet<String>,
    kinds: std::cell::RefCell<HashMap<String, Source>>,
}

impl Noise {
    pub fn new(settings: &Settings, now: i64, bots: HashSet<String>) -> Self {
        Noise {
            eff: settings.effective(now),
            rules: settings.rules.clone(),
            bots,
            kinds: Default::default(),
        }
    }

    /// Nothing would change: skip the work.
    pub fn is_off(&self) -> bool {
        self.rules.is_empty() && self.eff == Effective::default()
    }

    pub fn verdict(&self, item: &Item) -> Verdict {
        noise::classify_with(&self.eff, &self.rules, item)
    }

    /// Person, agent or bot.
    pub fn source(&self, s: &Store, account: &str) -> Source {
        if let Some(k) = self.kinds.borrow().get(account) {
            return *k;
        }
        let k = if self.bots.contains(account) {
            Source::Bot
        } else {
            let row: Option<(String, bool)> = s
                .conn
                .query_row(
                    "SELECT handle, agent FROM accounts WHERE id = ?1",
                    [account],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            match row {
                Some((h, _)) if h == "furnace" => Source::Bot,
                Some((_, true)) => Source::Agent,
                _ => Source::Person,
            }
        };
        self.kinds.borrow_mut().insert(account.to_string(), k);
        k
    }

    /// What a feed row's latest activity is, for its `noise` mark.
    pub fn card_item<'a>(&self, s: &Store, card: &'a PostCard) -> Item<'a> {
        let (author, run) = match &card.bump {
            Some(b) => (b.who.id.as_str(), b.kind == "run"),
            None => (card.author.id.as_str(), false),
        };
        let source = self.source(s, author);
        let is_digest = card.card.as_ref().is_some_and(|c| c["kind"] == "digest");
        let signal = match source {
            _ if run => Signal::RunResult,
            Source::Bot if is_digest => Signal::BotDigest,
            Source::Bot => Signal::BotPost,
            Source::Agent => Signal::AgentProgress,
            Source::Person => Signal::Activity,
        };
        Item {
            signal,
            source,
            author: Some(author),
            workflow: None,
            followed: card.followed,
        }
    }

    /// The row's mark; what the viewer wrote last is never marked.
    pub fn card_mark(&self, s: &Store, viewer: &str, card: &PostCard) -> Option<Mark> {
        if self.is_off() {
            return None;
        }
        let item = self.card_item(s, card);
        if item.author == Some(viewer) {
            return None;
        }
        self.verdict(&item).mark()
    }
}

impl Store {
    /// The person's noise settings, as last synced (defaults: level all).
    pub fn noise_settings(&self) -> Result<Settings> {
        Ok(self
            .meta_get(NOISE_KEY)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default())
    }

    /// Accounts this replica knows are bots.
    pub fn noise_bots(&self) -> Result<HashSet<String>> {
        Ok(self
            .meta_get(NOISE_BOTS_KEY)?
            .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
            .unwrap_or_default()
            .into_iter()
            .collect())
    }

    /// Settings and bots from the library, for one read now.
    pub fn noise(&self) -> Result<Noise> {
        Ok(Noise::new(
            &self.noise_settings()?,
            blastfurnace_proto::now_ms(),
            self.noise_bots()?,
        ))
    }
}
