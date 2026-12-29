# Client core source (`src/`)

**One job:** everything an app does on the person's device: sign-in,
the encrypted replica, sync, the outbox, and one JSON action API.
Start with `lib.rs` (`Client`, `CLIENT_FEATURES`) and `actions.rs`
(`ACTIONS`, the dispatcher). `actions.rs` is large: grep
for the action name.

Flat files, by area:

- **Core:** `lib.rs`, `actions.rs`, `net.rs` (sign-in, push, pull),
  `readsync.rs`, `locks.rs` (second lock), `logs.rs` (PLE1 logs),
  `discover.rs` and `git_server.rs` (`find_server`), `onboarding.rs`
  (email, invites, pairing, Git), `search.rs`.
- **Posts and chat:** `cards.rs` (`card_action`, confirm rules),
  `chat.rs`, `everyday.rs`, `communities.rs`, `moderation.rs`,
  `attach.rs`, `voice.rs`, `e2ee.rs`.
- **Agents:** `acp/` (own README), `sandbox/` (own README), `isolation/` (own README), `worktree/` (own README), `ai_lend.rs`, `skills.rs`,
  `tools.rs`, `transcripts.rs`, `machines.rs` (searching your other machines), `jobs.rs` (jobs you write to yourself), `secrets.rs` (an agent's run asking a person for a secret), `mail_asks.rs` (asking a person's own mail app for an email), `jj.rs`, `mcp.rs` (`blastfurnace mcp`
  and the server's `/mcp`), `uimap.rs`.
- **Tests** (all `#[cfg(test)]`): `tests.rs` (the big end-to-end file:
  a real server on loopback, two clients) and `tests_*.rs`,
  `*_tests.rs`, one per feature area; `../tests/` holds multi-server
  tests (federation, hub, weld).

**Rules:** a new action goes in `ACTIONS` with a one-line description
(a test checks it) and its capabilities from `capability.rs`; one that
reads or writes local files gets a case in `local_paths_tests.rs`; a new card
button's confirm rule goes in `cards.rs`.

**Read first:** `docs/ARCHITECTURE.md` (the action API), then the spec
or [docs/protocol](../../../docs/protocol/README.md) section for the feature.

**Don't load:** `tests.rs` whole (about 6,000 lines); grep for the test.
