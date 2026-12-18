# Slack bridge (`slack/`)

**One job:** a live bridge between a team's own Slack channels and spaces
(feature `slack`), so a team can run both while it moves over. Not Weld
(another company's Slack: `../weld/`) and not the Smelter (one-off
imports: `../smelter/`).

| File | What it holds |
| --- | --- |
| `mod.rs` | Connecting a workspace, channel links, messages both ways, Socket Mode |
| `text.rs` | Slack mrkdwn to Markdown and back; titles, permalinks, reactions |
| `ws.rs` | A small WebSocket client (also used by Flux relays) |

**Read first:** [protocol reference: Slack](../../../../docs/protocol/integrations.md#slack-slack) and
[SECURITY.md: Slack](../../../../docs/SECURITY.md#slack).

**Tests:** unit tests in each file; end to end
`slack_channels_bridge_both_ways` in
`crates/blastfurnace-client/src/tests.rs`.
