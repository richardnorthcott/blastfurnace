# Blastfurnace

Blastfurnace 🔥🔥🔥 is an open protocol and server for teams to talk and get work
done: posts with threaded replies instead of a chat firehose, tasks and
boards inside the discussion, agents that report back in the thread they
were asked in, and code, diffs, pull requests, issues and releases as
first-class posts. Every change is a signed event, so a server can't forge
what a member said, and history is tamper-evident.

This repository holds the protocol, the engine every server and client
shares, the reference server, the client core and the `blastfurnace` command line
client. Smithy is Enfour's app for it; any app
can be built on the client core here.

> **Status: 1.0.** The protocol and the HTTP API are stable: 1.x servers
> and apps keep working together, and changes within 1.x only add. Some
> features are still marked preview, such as end-to-end encrypted spaces.
> See [CHANGELOG.md](CHANGELOG.md) for each release and
> [ROADMAP.md](ROADMAP.md) for what comes next.

## What is here

| Path | What it is | Licence |
| --- | --- | --- |
| `crates/blastfurnace-proto` | The protocol: operations, signed events, hybrid Ed25519 + ML-DSA-65 device keys, canonical JSON | GPL-3.0-or-later + app store permission |
| `crates/blastfurnace-engine` | Applies events to an encrypted SQLite (SQLCipher) store and answers every query (feed, lanes, comment tree, tasks) | GPL-3.0-or-later + app store permission |
| `crates/blastfurnace-search` | Full-text search over posts, comments, code, tasks, runs and the Library | GPL-3.0-or-later + app store permission |
| `crates/blastfurnace-client` | The client core: sign-in, sync, offline outbox, and one JSON action API for every app | GPL-3.0-or-later + app store permission |
| `crates/blastfurnace-ffi` | C interface to the client core (`blastfurnace.h`) for apps in Swift, Kotlin, C and others | GPL-3.0-or-later + app store permission |
| `crates/blastfurnace-cli` | `blastfurnace`, the command line client (scripts, bots, agents) | GPL-3.0-or-later + app store permission |
| `crates/blastfurnace-server` | The reference server: accounts, the ordered event log, long-poll sync, invites, audit log, forge webhooks, post-quantum TLS | AGPL-3.0-or-later |
| `editors/` | Add-ons that send code from your editor to a thread | GPL-3.0-or-later + app store permission |
| `docs/` | Architecture, protocol, security and running notes | CC BY 4.0 |

See [LICENSE](LICENSE) for what the licences mean in practice.

## Quick starts

Step by step, from install to a first admin, the web client, the CLI,
backups and upgrades: [macOS](docs/quickstart/macos.md),
[Linux](docs/quickstart/linux.md) (systemd) and
[Docker](docs/quickstart/docker.md) (`Dockerfile` and `compose.yaml` here).

## Install with Homebrew

On macOS or Linux, Homebrew installs the server (`blastfurnace-server`) and
the command line client (`blastfurnace`):

```bash
brew install richardnorthcott/tap/blastfurnace
```

Run the server in the background, starting again at login:

```bash
brew services start blastfurnace
```

It listens on 127.0.0.1:8640 and keeps its encrypted data in
`$(brew --prefix)/var/blastfurnace`. Back up `db.key` from there somewhere
separate: without it the data can't be read. Until it has an admin the
server waits for setup (loopback only, no registrations); register the
admin with the setup token it wrote to its data folder:

```bash
BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace register server=http://127.0.0.1:8640 handle=me name="Me" \
  setup_token="$(cat "$(brew --prefix)/var/blastfurnace/setup-token")"
```

`brew upgrade blastfurnace` updates it, and `brew services stop blastfurnace`
stops it. More in [docs/RUNNING.md](docs/RUNNING.md).

## Build from source

You need Rust (stable) and a C compiler. On Linux you also need OpenSSL's
development headers (`libssl-dev` or `openssl-devel`) for SQLCipher.

```bash
cargo test --workspace   # the tests
scripts/check.sh         # every check a change must pass, all on your machine
```

[docs/TESTING.md](docs/TESTING.md) says what is tested and how to run less.

```bash
cargo build -p blastfurnace-server -p blastfurnace-cli
```

```bash
./target/debug/blastfurnace-server --data ./dev-data serve --listen 127.0.0.1:8640 --name "Dev"
```

Make the server admin (a new server waits for this before it lets anyone
register or listens beyond loopback):

```bash
BLASTFURNACE_PASSWORD='a long passphrase' ./target/debug/blastfurnace-server --data ./dev-data admin create --handle me --name "Me"
```

Or register with the setup token it printed and wrote to
`./dev-data/setup-token` (`setup_token=…`).

On a machine short of memory, add `-j2` to the cargo commands.

### The web client

The server serves a web client at `/web`. The browser makes its own
signing key, so posts from the web are signed by their author like posts
from the apps. It needs the signing code built as WebAssembly, which the
release archives include; from source:

```bash
rustup target add wasm32-unknown-unknown
```

```bash
scripts/build-web.sh
```

Then start the server from the repository folder, or set
`BLASTFURNACE_WEB_DIR` to the `web` folder, and open
http://127.0.0.1:8640/web.

### The dashboard

Server admins see the server's health, queues, connectors and the last
week at `/dashboard`, in the browser or inside Smithy. See
[Running it: the dashboard](docs/RUNNING.md#the-dashboard).

## Documentation

- [docs/FEATURES.md](docs/FEATURES.md): a tour of what it does
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the pieces fit, the data model, sync
- [docs/protocol/](docs/protocol/README.md): events, operations and the HTTP API
- [docs/spec/](docs/spec/blastfurnace-protocol-1.0.md): the normative protocol specification (1.0 draft) and its test vectors
- [docs/SECURITY.md](docs/SECURITY.md): keys, encryption, transport, threat model, known gaps
- [docs/quickstart/](docs/quickstart/README.md): quick starts for macOS, Linux and Docker
- [docs/RUNNING.md](docs/RUNNING.md): running a server, the CLI, linking the client core
- [docs/reference/](docs/reference/README.md): the [HTTP API](docs/reference/http-api.md) (also as [OpenAPI 3.1](docs/reference/openapi.json), checked against each release), the [client actions](docs/reference/actions.md) and the [MCP tools](docs/reference/mcp.md), generated from the code
- [docs/GUARANTEES.md](docs/GUARANTEES.md): what is guaranteed, with the test that proves each promise
- [docs/TESTING.md](docs/TESTING.md): what the checks cover, running them, where tests live
- [docs/RELEASING.md](docs/RELEASING.md): versions and how releases are made

## Writing your own server or client

The protocol is open, and other implementations are welcome.

- **The specification**: [Blastfurnace Protocol 1.0 (draft)](docs/spec/blastfurnace-protocol-1.0.md)
  says exactly how events are encoded, signed (Ed25519 + ML-DSA-65) and
  ordered, which rules every replica applies, and what a server's HTTP API
  must do. Optional parts are marked with the feature name a server
  advertises at `/.well-known/blastfurnace`.
- **Test vectors**: [docs/spec/vectors.json](docs/spec/vectors.json) has
  canonical JSON, keys, signed events, anchor proofs and a company record,
  made by the reference code from fixed keys. Signatures are deterministic,
  so a deterministic signer reproduces them byte for byte. Check a copy
  with `cargo run -p blastfurnace-conformance -- --check-vectors docs/spec/vectors.json`.
- **The conformance suite**: point it at a test server (it makes accounts,
  spaces and posts) and it checks the server over HTTP, citing the spec
  section of each check:

  ```bash
  cargo run -p blastfurnace-conformance -- --server http://127.0.0.1:8640
  ```

  Add `--json` for a machine-readable report, and `--invite <code>` (twice)
  for a server without open registration. It exits non-zero if a check
  fails. Checks of optional features run only when the server advertises
  them. The reference server runs it in its own tests.

## Getting involved

- Questions and ideas: open an issue.
- Bugs: open an issue with the bug template.
- Security problems: **don't open an issue**; follow [SECURITY.md](SECURITY.md).
- Code: read [CONTRIBUTING.md](CONTRIBUTING.md) first. Contributions need a
  signed [Contributor Licence Agreement](CLA.md).

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md). How
decisions are made is in [GOVERNANCE.md](GOVERNANCE.md), and what changed in
each version is in [CHANGELOG.md](CHANGELOG.md).

## Licence

Copyright © 2026 Enfour, Inc. The server is AGPL-3.0-or-later; the protocol,
engine, client core and CLI are GPL-3.0-or-later with an app store
permission; the documentation is CC BY 4.0. Enfour also offers the code
under a commercial licence. "Blastfurnace" and "Smithy" are names of Enfour,
Inc.; see [TRADEMARKS.md](TRADEMARKS.md).
