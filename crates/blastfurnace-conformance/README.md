# blastfurnace-conformance

**One job:** a black-box conformance suite for any Blastfurnace server
(it talks only HTTP and checks the spec's MUSTs, naming each section),
and the generator of the spec's test vectors.

**Key files** (`src/`): `main.rs` (`blastfurnace-conformance --server
<url>`), `lib.rs` (options, results), `checks.rs` (core checks, in
order), `feature_checks.rs`, `chat_checks.rs`, `community_checks.rs`,
`fed_checks.rs` (each runs only when the server advertises the feature),
`vectors.rs` (test vectors), `openapi.rs` (the server's OpenAPI
description, from its source), `openapi_diff.rs` (breaking changes
between two descriptions), `openapi_live.rs` (a sample of routes
checked against the description on a live server).

**Read first:** spec §13 (Conformance) and Appendix A in the [spec](../../docs/spec/blastfurnace-protocol-1.0.md).

**Generated files:** `docs/spec/vectors.json`. Regenerate with
`cargo run -p blastfurnace-conformance -- --vectors > docs/spec/vectors.json`;
`tests/conformance.rs` fails when it is stale.

`docs/reference/openapi.json`: regenerate with
`BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi`;
`tests/openapi.rs` fails when it is stale, compares it with the last
release's `openapi-X.Y.Z.json` and runs the live check.

**Don't load:** `docs/spec/vectors.json`, `docs/reference/openapi*.json`.

**Tests:** `tests/conformance.rs` runs the whole suite against the
reference server in process.
