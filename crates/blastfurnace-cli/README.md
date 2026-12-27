# blastfurnace-cli

**One job:** `blastfurnace`, the client from a terminal: every client
core action as JSON in and out (for scripts, bots and agents), a
terminal UI for people, and `worker`, which makes the machine a node
that runs agents.

**Key files** (`src/`): `main.rs` (argument parsing into actions, the
library key, `help`), `tui.rs` (`blastfurnace tui`), `worker.rs`
(`blastfurnace worker`: runs Claude Code, Codex and ACP agents for
Forge Floor), `machine.rs` (`blastfurnace machine`: makes a t3os or other
Linux PC a node that starts with it).

**Read first:** `docs/RUNNING.md` (CLI). The actions themselves live in
`crates/blastfurnace-client/src/actions.rs`; add new ones there, not here.

**Tests:** worker and agent runs are covered end to end in
`crates/blastfurnace-client/src/tests_floor.rs`, `tests_acp.rs` and
`tests_ai_lend.rs`.
