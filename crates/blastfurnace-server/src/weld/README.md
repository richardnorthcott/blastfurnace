# Weld (`weld/`)

**One job:** link a space of this company with a channel in another
company's Slack workspace, like Slack Connect across the two platforms
(spec §15). Not the same-company Slack bridge (`../slack/`).

Two ends, which may be the same server:

| File | What it holds |
| --- | --- |
| `mod.rs` | Shared types and settings (start here) |
| `company.rs` | The company end: invites, the WeldLink with a space, policy |
| `gateway.rs` | The Slack-facing end: one Slack app, installs, messages both ways |
| `routes.rs` | HTTP: Slack's routes, signed gateway-to-company routes, app routes |

Wire records and the card rule: `crates/blastfurnace-proto/src/weld.rs`.
The Slack app manifest: `docs/weld-slack-manifest.json`.

**Read first:** spec §15, [protocol reference: Weld](../../../../docs/protocol/federation.md#weld-weld),
[SECURITY.md: Weld](../../../../docs/SECURITY.md#weld).

**Tests:** unit tests in `company.rs`;
`crates/blastfurnace-client/tests/weld.rs` (a gateway on a second server
and a stand-in Slack).
