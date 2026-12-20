# The Smelter: importing history (`smelter/`)

**One job:** import a team's history into Blastfurnace from exports and
APIs (Slack, Discord, Jira, Asana, Trello, Linear, ClickUp, monday.com,
Kintone), safely and without duplicating anything on a rerun.

Every source is read into one model, planned, then written:

| File | What it holds |
| --- | --- |
| `mod.rs` | Jobs, planning, writing, the routes (start here) |
| `model.rs` | The common bundle: containers, people, items, comments |
| `slack.rs`, `discord.rs`, `trello.rs` | Readers for those exports |
| `sheets.rs`, `csv.rs` | CSV exports (Jira, Asana, Linear, ClickUp, monday.com) |
| `api.rs` | Importing over a tool's API, with the `../tongs/` clients |
| `kintone.rs`, `kintone_csv.rs` | A Kintone app over its API with attachments, and its CSV export |
| `zip.rs` | A strict in-memory ZIP reader for uploads |

**Read first:** [protocol reference: the Smelter](../../../../docs/protocol/smelter.md#importing-history-the-smelter-smelter)
and [SECURITY.md: Imports](../../../../docs/SECURITY.md#imports-the-smelter) (archive limits).

**Tests:** unit tests in each reader; end to end in
`crates/blastfurnace-client/src/smelter_tests.rs` (Kintone: `tests_kintone.rs`).
