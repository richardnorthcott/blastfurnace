# Blastfurnace: notes for agents and contributors

Blastfurnace is an open protocol and server for team discussion: posts with
threaded replies, tasks, agent runs, code and pull requests, all as signed
events. The same engine applies events on the server (host) and in every
client (replica). Smithy is Enfour's app on top of the client core here.

Read this first, then only the README of the folder you work in. Each
crate and each big source folder has a `README.md` that says what it does,
where to start and which tests cover it.

## Crates

| Crate | One job |
| --- | --- |
| `blastfurnace-proto` | Wire format: ops, signed events, keys, canonical JSON, card rules |
| `blastfurnace-engine` | Applies events to SQLCipher; permissions (`apply.rs`); queries |
| `blastfurnace-search` | Encrypted Tantivy search index on devices (CJK aware) |
| `blastfurnace-client` | Client core: sync, outbox, the JSON action API (`actions.rs`) |
| `blastfurnace-ffi` | C interface (`blastfurnace.h`) for apps |
| `blastfurnace-wasm` | Device keys and event signing for the browser client in `web/` |
| `blastfurnace-cli` | The `blastfurnace` command line client and `worker` |
| `blastfurnace-server` | Reference server (AGPL): HTTP API, host log, every feature's routes |
| `blastfurnace-flux` | Buzz and Nostr bridge (Flux) |
| `blastfurnace-conformance` | Black-box conformance suite and spec test vectors |

## Where each topic lives

- How it fits together: `docs/ARCHITECTURE.md`. What it does: `docs/FEATURES.md`.
- The normative spec: `docs/spec/blastfurnace-protocol-1.0.md` (look up the
  section in its Contents; don't read it whole).
- Everything the spec doesn't cover yet, one file per area:
  `docs/protocol/` (index: `docs/protocol/README.md`; open only the file
  you need).
- Running and admin: `docs/RUNNING.md`. Threat model and controls:
  `docs/SECURITY.md`. Writing in from other apps: `docs/INTEGRATIONS.md`.
  Communities and bots: `docs/COMMUNITIES.md`. Releases: `docs/RELEASING.md`.

## Rules (`scripts/check.sh` checks most)

- Before pushing, run `scripts/check.sh` (fmt, clippy `-D warnings`, the
  generated-docs check, REUSE, workspace tests, `scripts/smoke.sh`,
  `cargo deny`, the wasm build; `-j2`; `--quick` stops before the tests;
  what each covers: `docs/TESTING.md`). There is no hosted
  CI and no GitHub Actions: checks and releases run locally
  (`scripts/release.sh`, `docs/RELEASING.md`).
- Every new source file starts with the SPDX header its crate uses
  (`blastfurnace-server`, `blastfurnace-flux` and the server's HTML pages:
  AGPL-3.0-or-later; other crates: GPL-3.0-or-later WITH
  AdditionRef-Blastfurnace-app-store-exception). Markdown under `docs/`
  and `*.md` are CC BY 4.0 through `REUSE.toml`.
- Rules about who may do what go in `blastfurnace-engine` (`apply.rs`), never
  only in the server or an app.
- New client actions go in `ACTIONS` (`crates/blastfurnace-client/src/actions.rs`)
  with a description and its capabilities (`capability.rs`: what it can do,
  which decides what an MCP connection may do with it). An empty list doesn't
  compile. A parameter that adds a capability goes in `PARAMS` there.
- Feature names: add to both `FEATURES` (server `lib.rs`) and
  `CLIENT_FEATURES` (client `lib.rs`); the lists stay identical and sorted.
  Declare what each new one (or a raised version) needs of the app and the
  server in `NEEDS` (proto `features.rs`), with its new actions, ops and
  routes; a test fails otherwise. How: `docs/protocol/basics.md`, "New
  features say what they need".
- Card buttons: a new action goes in `CARD_ACTIONS` (proto `lib.rs`), its
  confirm rule in client `cards.rs`, and its row in `CARD_ACTION_DOCS`
  (client `generated_docs.rs`), which writes spec §5.13's table.
- Engine schema changes: append a new entry to `MIGRATIONS` in
  `crates/blastfurnace-engine/src/schema.rs`; never edit or reorder old ones.
- Protocol changes: update the spec or the right `docs/protocol/` file, keep
  old events readable, and add a line under `[Unreleased]` in `CHANGELOG.md`.
- Generated sections (between `<!-- generated:NAME begin -->` and
  `<!-- generated:NAME end -->`: spec §5.13 card actions, §7.4 feature
  lists, the `docs/protocol/` index, the `docs/reference/` tables of HTTP
  routes, actions and MCP tools) are never edited by hand. Regenerate with
  `BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs`;
  without the variable the test fails when they are stale.
  `docs/reference/openapi.json` (OpenAPI 3.1, made from the server's
  source) is regenerated with
  `BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi`;
  `docs/reference/openapi-X.Y.Z.json` are frozen releases: never edit them.
  `docs/spec/vectors.json` is regenerated with
  `cargo run -p blastfurnace-conformance -- --vectors > docs/spec/vectors.json`.
  `docs/spec/vectors-X.Y.Z.json` are frozen from releases: never edit them.

## Don't load

`target/`, `target-agents/`, `Cargo.lock`, `docs/spec/vectors*.json`,
`docs/reference/openapi*.json` (query with `jq`),
`web/blastfurnace.wasm`, `crates/blastfurnace-ffi/blastfurnace.h` (unless
changing the C API), the inline HTML pages in `crates/blastfurnace-server/src/`
(`*.html`), and `CHANGELOG.md` beyond `[Unreleased]`. Search with `grep`
before opening a large file (`mail.rs`, `apps.rs`, `community.rs`, `actions.rs`).
