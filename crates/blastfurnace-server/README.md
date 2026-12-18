# blastfurnace-server

**One job:** the reference server (AGPL-3.0-or-later): accounts and
devices, the ordered event log (the engine in `Mode::Host`), long-poll
sync, invites, the audit chain, post-quantum TLS, and every optional
feature's HTTP API.

**Start in:** `src/README.md` (files grouped by area), `src/lib.rs`
(the router and `FEATURES`), `src/main.rs` (`blastfurnace-server`
commands). Big feature folders have their own README.

**Read first:** `docs/ARCHITECTURE.md`, spec §8 (HTTP API) in the
[spec](../../docs/spec/blastfurnace-protocol-1.0.md), and the [docs/protocol](../../docs/protocol/README.md) section of the feature you
touch. Running it: `docs/RUNNING.md`; threats: `docs/SECURITY.md`.

**Rules:** new features get a name in `FEATURES` here and in the
client's `CLIENT_FEATURES` (identical, sorted). Permission rules belong
in `blastfurnace-engine`, not here. Requests to addresses people give go
through `src/outbound.rs`.

**Don't load:** `src/*.html` and `src/desk/*.js` (served as-is).

**Tests:** unit tests in most files; end to end in
`crates/blastfurnace-client` (`src/tests*.rs`, `tests/`); conformance in
`crates/blastfurnace-conformance`.
