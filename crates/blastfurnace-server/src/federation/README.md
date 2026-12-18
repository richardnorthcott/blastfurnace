# Federation (`federation/`)

**One job:** spaces shared between two companies' servers (spec §14):
finding a peer, signed server-to-server requests, invites, replicating a
shared space's events, and files, voice and fork links across servers.

| File | What it holds |
| --- | --- |
| `mod.rs` | Peers, keys and pinning, invites, replication, policy (start here) |
| `routes.rs` | HTTP: `/v1/federation/` (signed), `/v1/admin/federation/`, `/v1/spaces/{id}/federation` |
| `files.rs` | Files in shared spaces (§14.9) |
| `voice.rs` | Voice rooms relayed to a room's home (§14.10) |
| `forks.rs` | Fork links between a community and its fork (§14.11) |

The wire records (invites, rotations) and RFC 9421 signing live in
`crates/blastfurnace-proto/src/federation.rs` and `httpsig.rs`.

**Read first:** spec §14 (`docs/spec/blastfurnace-protocol-1.0.md`), then
[protocol reference: Federation](../../../../docs/protocol/federation.md#federation-federation) and
[SECURITY.md: Federation](../../../../docs/SECURITY.md#federation).

**Tests:** `crates/blastfurnace-client/tests/federation.rs` (two servers)
and `federation_platform.rs` (three servers: files, voice, forks); the
conformance suite's `fed_checks.rs`.
