# blastfurnace-client

**One job:** the client core every app, the CLI and bots share: sign-in,
the encrypted local replica (the engine in `Mode::Replica`), the offline
outbox, long-poll sync, and one JSON action API
(`{"action": "...", ...}` in, `{"ok": ..., "result": ...}` out).

**Start in:** `src/README.md` (the files by area), `src/lib.rs`
(`Client`, `CLIENT_FEATURES`), `src/actions.rs` (`ACTIONS`),
`src/capability.rs` (what each action can do, and what MCP may use).
ACP agents: `src/acp/README.md`.

**Read first:** `docs/ARCHITECTURE.md` (Sync, The action API); for a
feature, its spec section or [docs/protocol](../../docs/protocol/README.md) section.

**Rules:** every action is in `ACTIONS` with a description (a test
fails otherwise). `CLIENT_FEATURES` stays identical to the server's
`FEATURES`. Each action names its capabilities (`src/capability.rs`).

**Tests:** most end-to-end tests of the whole system live here, because
they need a server and clients: `src/tests.rs` and `src/tests_*.rs`
(one server), `tests/` (federation, hub and Weld with several servers).
They are slow; run one with
`cargo test -p blastfurnace-client --lib <name>`.
