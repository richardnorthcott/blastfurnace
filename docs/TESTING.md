# Testing Blastfurnace

Everything here runs on your own machine. There is no hosted CI: nothing
runs when you push or open a pull request. No test needs an account, a key
or the internet (`cargo deny` fetches the list of known security problems);
other services (forges, Slack, Teams, Linear, Kintone and
so on) are stood in for by small servers on 127.0.0.1 inside the tests.
Cargo does fetch the dependencies the first time.

## Before you push

```bash
scripts/check.sh
```

| Check | What it covers | Needs | In `--quick` |
| --- | --- | --- | --- |
| rustfmt | Formatting | | yes |
| clippy | Every crate and test builds, with no warnings | | yes |
| Generated docs | The reference tables and `openapi.json` match the code | | yes |
| Guarantees | Every test named in [GUARANTEES.md](GUARANTEES.md) exists | `python3` | yes |
| REUSE | Every file says its licence | `reuse` | yes |
| Syntax | The shell scripts and the web client's JavaScript parse | `node` | |
| Tests | All unit and end-to-end tests | | |
| Smoke test | The built programs work together (`scripts/smoke.sh`) | `curl` | |
| cargo deny | Licences and known security problems of dependencies | `cargo-deny` | |
| WebAssembly | The browser client's signing module builds | the wasm target | |

A check whose tool is missing is skipped and listed at the end, so "All
checks passed." means that every one ran. `--strict` makes a skipped check
a failure; maintainers use it before a release. To install them all:

```bash
rustup component add rustfmt clippy
rustup target add wasm32-unknown-unknown
cargo install --locked cargo-deny
pip install "reuse[charset-normalizer]"
```

`JOBS` and `THREADS` (both 2 unless set) say how much of the machine to
use: `JOBS=8 THREADS=8 scripts/check.sh`.

## Running less

```bash
cargo test -p blastfurnace-engine                  # one crate
cargo test -p blastfurnace-client --lib kintone    # tests with a word in their name
scripts/smoke.sh --release                         # the programs as people install them
```

## Where tests live

| Place | What is tested there |
| --- | --- |
| `#[cfg(test)]` modules beside the code | One function or rule |
| `crates/blastfurnace-engine/src/` | Who may do what, events in any order, database upgrades |
| `crates/blastfurnace-client/src/tests*.rs` | End to end: a real server and clients in one process, and every connector against its stand-in |
| `crates/blastfurnace-client/tests/` | Several servers: federation, hubs, Weld, carriers (Reticulum against a switch, or over the real thing with a Python that has it in `RETICULUM_PYTHON`; several and one-way ones with the example) |
| `integrations/carriers/reticulum/test_carrier.py` | The Reticulum carrier: version checks, and two of them over the installed Reticulum |
| `crates/blastfurnace-conformance/` | The protocol from outside, over HTTP, against any server |
| `docs/spec/vectors.json` | Test vectors for other implementations |

A new feature needs an end-to-end test of it working and of it being
refused to people who may not use it; a fixed bug needs a test that fails
without the fix. Rules about who may do what are tested in the engine.

In tests, use `example.com` addresses and obviously made-up names and
tokens, never contact a real service, and don't rely on how fast the
machine is: wait for the thing itself, not for a number of seconds.

## Testing another server

The conformance suite checks any server that speaks the protocol. It makes
accounts and posts, so give it a test server:

```bash
cargo run -p blastfurnace-conformance -- --server http://127.0.0.1:8640
```

## Linux and Docker

The same script runs on Linux (install `libssl-dev` or `openssl-devel`
first). `docker build -t blastfurnace .` builds the image from the same
source; it isn't part of `scripts/check.sh`.
