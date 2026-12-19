# Tongs: project tools as posts (`tongs/`)

**One job:** follow a project in Linear, Jira Cloud, Asana, Trello,
monday.com or ClickUp, and keep each issue as a post (feature `tongs`),
with actions back on the tool from the post's card (`tool_action`).

| File | What it holds |
| --- | --- |
| `mod.rs` | `Tool`, `Item`, connections, polling, items to posts, `tool_action` (start here) |
| `linear.rs`, `jira.rs`, `asana.rs`, `trello.rs`, `monday.rs`, `clickup.rs` | One API client per tool, mapped to the common `Item` |
| `pm.rs` | Jira's and Linear's sprints, epics, parents, fields and statuses, as a task on the post |

Basecamp is separate (`../basecamp.rs`); the Smelter reuses these
clients for whole-history imports (`../smelter/api.rs`).

**Read first:** [protocol reference: Project tools](../../../../docs/protocol/integrations.md#project-tools-tongs).

**Adding a tool:** a `Tool` variant in `mod.rs` and one file here that
reads items into `Item`, with unit tests against canned API answers.

**Tests:** unit tests in every file (no network); end to end against
stand-ins in `crates/blastfurnace-client/src/` (`tests.rs`,
`tests_projects.rs` for Jira, `tests_linear.rs`).
