# blastfurnace-flux

**One job:** the Nostr half of linking a Blastfurnace server (a furnace)
with Buzz communities: Nostr events, BIP-340 keys, relay messages,
bech32 and Flux's own event kinds with their post-quantum attestations.
No networking. AGPL-3.0-or-later, like the server.

**Key files** (`src/`): `event.rs` (NIP-01 events, Schnorr keys),
`flux.rs` (Flux kinds, `ATTESTATION_CTX`), `msg.rs` (client and relay
messages, NIP-42), `thread.rs` (where a reply sits), `bech32.rs`.

**Used by:** `crates/blastfurnace-server/src/flux/` (links, relays,
mapping); read its README for the server side.

**Read first:** spec §10.7 and [protocol reference: Flux](../../docs/protocol/flux.md#flux-buzz-and-nostr-flux).

**Tests:** unit tests in each file; end to end in
`crates/blastfurnace-client/src/tests_flux.rs`.
