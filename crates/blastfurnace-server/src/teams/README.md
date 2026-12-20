# Microsoft Teams bridge (`teams/`)

**One job:** a live bridge between channels of the organisation's own
Microsoft Teams and spaces (feature `teams`). What it shares with the
Slack bridge (filing messages, cards, codes) is in `../bridge.rs`.

| File | What it holds |
| --- | --- |
| `mod.rs` | Connecting a tenant, the app manifest, teams, channels, links, people, routes |
| `auth.rs` | Microsoft's hosts, our tokens, checking Microsoft's, requests and their failures |
| `bring.rs` | What comes in: checked, queued, filed in order; history |
| `send.rs` | What goes out: the queue, retries, edits and deletes |
| `text.rs` | Teams' HTML to Markdown and back; permalinks, reactions |
| `standin.rs` | A stand-in for Microsoft for tests and trials (debug builds only) |

**Read first:** [protocol reference: Microsoft Teams](../../../../docs/protocol/integrations.md#microsoft-teams-teams) and
[SECURITY.md: Microsoft Teams](../../../../docs/SECURITY.md#microsoft-teams).

**Tests:** unit tests in each file; end to end
`crates/blastfurnace-client/src/tests_teams.rs`.
