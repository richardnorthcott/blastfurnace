# blastfurnace-conformance

**One job:** a black-box conformance suite for any Blastfurnace server
(it talks only HTTP and checks the spec's MUSTs, naming each section),
and the generator of the spec's test vectors.

**Key files** (`src/`): `main.rs` (`blastfurnace-conformance --server
<url>`), `lib.rs` (options, results), `checks.rs` (core checks, in
order), `feature_checks.rs`, `chat_checks.rs`, `community_checks.rs`,
`fed_checks.rs` (each runs only when the server advertises the feature),
`vectors.rs` (test vectors).

**Read first:** spec §13 (Conformance) and Appendix A in the [spec](../../docs/spec/blastfurnace-protocol-1.0.md).

**Generated file:** `docs/spec/vectors.json`. Regenerate with
`cargo run -p blastfurnace-conformance -- --vectors > docs/spec/vectors.json`;
`tests/conformance.rs` fails when it is stale.

**Don't load:** `docs/spec/vectors.json`.

**Tests:** `tests/conformance.rs` runs the whole suite against the
reference server in process.
