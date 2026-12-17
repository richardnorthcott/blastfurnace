// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Flux: the Nostr half of linking a Blastfurnace server (a furnace) with
//! Buzz communities and other Nostr relays.
//!
//! This crate is the protocol, with no I/O: Nostr events and their ids
//! and BIP-340 signatures (NIP-01), `npub` encoding (NIP-19), relay
//! messages and authentication (NIP-01, NIP-42), thread tags (NIP-10,
//! NIP-22 and Buzz's own), and Flux's event kinds with their ML-DSA
//! attestations. The server's `flux` module does the connecting.

pub mod bech32;
pub mod event;
pub mod flux;
pub mod msg;
pub mod thread;

pub use event::{now_secs, Event, Keys, Unsigned};

/// Event kinds Flux reads or writes.
pub mod kind {
    /// NIP-01 profile.
    pub const PROFILE: u32 = 0;
    /// NIP-09 deletion request.
    pub const DELETION: u32 = 5;
    /// NIP-25 reaction.
    pub const REACTION: u32 = 7;
    /// NIP-29 group chat; Buzz's stream message.
    pub const CHAT: u32 = 9;
    /// NIP-7D forum thread.
    pub const THREAD: u32 = 11;
    /// NIP-22 comment.
    pub const COMMENT: u32 = 1111;
    /// NIP-29 put-user and remove-user (moderation).
    pub const GROUP_PUT_USER: u32 = 9000;
    pub const GROUP_REMOVE_USER: u32 = 9001;
    /// NIP-29 delete-event (an admin's delete).
    pub const GROUP_DELETE_EVENT: u32 = 9005;
    /// NIP-65 relay list.
    pub const RELAY_LIST: u32 = 10002;
    /// NIP-42 authentication (never stored).
    pub const AUTH: u32 = 22242;
    /// NIP-29 group metadata, admins and members (signed by the relay).
    pub const GROUP_METADATA: u32 = 39000;
    pub const GROUP_ADMINS: u32 = 39001;
    pub const GROUP_MEMBERS: u32 = 39002;
    /// Buzz: stream message v2, an edit, member added or removed, forum
    /// post and forum comment.
    pub const BUZZ_STREAM_V2: u32 = 40002;
    pub const BUZZ_EDIT: u32 = 40003;
    pub const BUZZ_MEMBER_ADDED: u32 = 44100;
    pub const BUZZ_MEMBER_REMOVED: u32 = 44101;
    pub const BUZZ_FORUM_POST: u32 = 45001;
    pub const BUZZ_FORUM_COMMENT: u32 = 45003;
    /// Flux (this crate; see `flux`).
    pub const FLUX_APPROVAL_REQUEST: u32 = 4640;
    pub const FLUX_APPROVAL: u32 = 4641;
    pub const FLUX_ANNOUNCEMENT: u32 = 31640;
    pub const FLUX_IDENTITY_CLAIM: u32 = 31641;
    pub const FLUX_IDENTITY_ATTESTATION: u32 = 31642;
}
