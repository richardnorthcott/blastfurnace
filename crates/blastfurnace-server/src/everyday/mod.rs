// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! More everyday chat, past `chat`: what a team leaving Slack or a
//! community leaving Discord looks for on the first day. Mutes, folders and
//! a person's own settings (`personal`), server categories of spaces
//! (`categories`), read receipts (`receipts`), translation (`translate`)
//! and space exports (`export`). See docs/PARITY.md.

pub mod categories;
pub mod export;
pub mod noise;
pub mod personal;
pub mod receipts;
pub mod translate;

use crate::Shared;
use axum::Router;

/// Every table these keep, for `db::migrate`.
pub fn schema() -> String {
    [
        personal::SCHEMA,
        noise::SCHEMA,
        categories::SCHEMA,
        receipts::SCHEMA,
        translate::SCHEMA,
        export::SCHEMA,
    ]
    .concat()
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .merge(personal::routes())
        .merge(noise::routes())
        .merge(categories::routes())
        .merge(receipts::routes())
        .merge(translate::routes())
        .merge(export::routes())
}
