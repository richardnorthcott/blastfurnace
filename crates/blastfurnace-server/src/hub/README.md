# Hub client (`hub/`)

**One job:** the server's side of the optional hub (spec §16): a
directory of servers, a relay, invite links, a blocklist, abuse reports,
push wake-ups and listings of communities and apps. A hub is never
required and never an authority.

| File | What it holds |
| --- | --- |
| `mod.rs` | Joining a hub, signed requests and answers, profiles, relay, blocklist (start here) |
| `routes.rs` | HTTP: admin routes under `/v1/admin/hub`, member routes under `/v1/hub` |
| `listings.rs` | Communities and apps listed in the hub's directory (§16.9) |

Wire records: `crates/blastfurnace-proto/src/hub.rs`.

**Read first:** spec §16, then [protocol reference: Hub](../../../../docs/protocol/federation.md#hub-hub) and
[SECURITY.md: Hub](../../../../docs/SECURITY.md#hub).

**Don't load:** `crates/blastfurnace-client/tests/reference_hub/` unless
you change hub behaviour; it is a stand-in hub for tests.

**Tests:** `crates/blastfurnace-client/tests/hub.rs`.
