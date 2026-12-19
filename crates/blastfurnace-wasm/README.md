# blastfurnace-wasm

**One job:** device keys and event signing for the web client, as
WebAssembly. A browser makes its own hybrid key and signs its events, so
posts from the web are as provably the author's as posts from the apps.

**Key files:** `src/lib.rs` (a plain C ABI: `bf_alloc`, `bf_call` with
JSON requests `generate`, `public`, `sign`, `new_id`). The page side is
`web/bf.js`; the web client is `web/`.

**Build:** `scripts/build-web.sh` (`scripts/check.sh` and `scripts/release.sh` build it too) writes
`web/blastfurnace.wasm`, which is not committed.

**Read first:** `docs/ARCHITECTURE.md`; spec §3 and §4 for keys and
events.

**Don't load:** `web/blastfurnace.wasm`.

**Tests:** unit tests in `src/lib.rs`; the wasm build step of `scripts/check.sh`.
