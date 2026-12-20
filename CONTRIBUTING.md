# Contributing to Blastfurnace

Thank you for helping. This page says how to get a change in.

> **Not yet open to outside code.** Until the Contributor Licence Agreement
> is final and we are recording signatures, we can't merge pull requests
> from outside Enfour. Issues, bug reports and ideas are welcome now.

## Before you start

- For anything bigger than a small fix, open an issue first and say what
  you plan. It saves you work if the change doesn't fit.
- Security problems go through [SECURITY.md](SECURITY.md), never a public
  issue or pull request.
- Everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## The Contributor Licence Agreement

Enfour, Inc. licenses this code under the GPL and AGPL, and also under a
commercial licence, which pays for the work. So that both stay possible,
everyone signs the [CLA](CLA.md) before their first change is merged. You
keep the copyright in your contribution; the CLA lets Enfour license it
under other terms as well. A maintainer asks you to sign on your first
pull request (nothing runs on GitHub Actions); it takes one comment.

## Setting up

You need Rust (stable, with `rustfmt` and `clippy`) and a C compiler. On
Linux, install OpenSSL's development headers (`libssl-dev` on Debian and
Ubuntu, `openssl-devel` on Fedora).

```bash
cargo test --workspace
```

## Making a change

1. Fork the repository and make a branch from `main`.
2. Keep each pull request to one change. Small ones are reviewed faster.
3. Before you push, run every check locally (there is no hosted CI):

   ```bash
   scripts/check.sh
   ```

   It takes a while the first time. `scripts/check.sh --quick` runs only the
   fast checks, for use while you work. A check whose tool you don't have is
   skipped and listed at the end; a maintainer runs all of them before
   merging. [docs/TESTING.md](docs/TESTING.md) says what each check covers,
   how to run one test, and where to add yours.

   Some sections of the docs are generated from the code (the spec's card
   actions table and feature lists, the protocol index), between
   `<!-- generated:NAME begin -->` and `<!-- generated:NAME end -->`
   comments. Don't edit them by hand; after changing `FEATURES`,
   `CARD_ACTIONS` or the protocol docs, regenerate them with

   ```bash
   BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs
   ```

   The same test without the variable, run by `scripts/check.sh` and
   `cargo test --workspace`, fails when they are stale.

4. Add a line under **Unreleased** in [CHANGELOG.md](CHANGELOG.md) if people
   using Blastfurnace would notice the change.
5. Open a pull request and fill in the template.

New source files start with the copyright and licence header the other
files in the same crate use, for example:

```rust
// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later
```

## Rules of the code base

[AGENTS.md](AGENTS.md) is the short map of the repository (crates, where
each topic is documented, the checks a change must pass) for people and
coding agents alike; each crate and big source folder also has a
`README.md`.

- New client actions go in the `ACTIONS` list in
  `crates/blastfurnace-client/src/actions.rs` with a one-line description; a test
  checks that every action is documented.
- Rules about who may do what belong in `blastfurnace-engine` (`apply.rs`), never
  only in an app or the server, so every replica enforces the same rules.
- Any change to the event format or an operation is a protocol change:
  update the spec or [docs/protocol/](docs/protocol/README.md) and keep old events readable.
- Security-sensitive changes (keys, signatures, storage, sign-in, TLS) need
  a second reviewer.
- New dependencies must have a licence that `deny.toml` allows.

## Commit messages

Write the first line as a short summary of what the change does, in the
present tense ("Refuse events from removed devices"), under about 70
characters. Say why in the body if it isn't obvious.

## Review

A maintainer reviews every pull request. We aim to answer within a week.
When it's approved and the checks pass, a maintainer merges it.
