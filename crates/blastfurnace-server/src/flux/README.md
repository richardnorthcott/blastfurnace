# Flux: Buzz and Nostr (`flux/`)

**One job:** link this server (a "furnace") with Buzz communities over
Nostr: map forum posts and replies both ways and hold the relay
connections. The protocol half (events, BIP-340 keys, relay messages,
attestations) is the separate crate `crates/blastfurnace-flux`.

| File | What it holds |
| --- | --- |
| `mod.rs` | Links, settings, routes, the furnace key and attestation (start here) |
| `map.rs` | Nostr events to posts and comments, and back |
| `relay.rs` | One task per relay: WebSocket, NIP-42 auth, subscriptions |

The WebSocket client is shared with Slack: `../slack/ws.rs`.

**Read first:** [protocol reference: Flux](../../../../docs/protocol/flux.md#flux-buzz-and-nostr-flux), spec
§10.7, and [SECURITY.md: Flux](../../../../docs/SECURITY.md#flux-buzz-and-nostr).

**Tests:** unit tests in `mod.rs`; end to end against a stand-in relay in
`crates/blastfurnace-client/src/tests_flux.rs`.
