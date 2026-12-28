# Versions and releases

## Version numbers

Blastfurnace follows [Semantic Versioning](https://semver.org): MAJOR.MINOR.PATCH.

- **Before 1.0** (0.x), any minor version may change the protocol or the
  HTTP API. Each change is listed under "Changed" in the changelog.
- **From 1.0**, a minor or patch version never breaks a client or server
  that works with the version before it. Breaking changes wait for the
  next major version.
- The **protocol** has its own version number, sent by servers in their
  capability list, so a client can tell what a server speaks no matter
  which build it runs. Events written by any older version stay readable.
- **Events written by a newer version** (a new op kind, or new members
  of one) are kept unread by apps that can't read them yet, which say how
  many and catch up when they are updated (spec §4.7). That holds for
  apps from 1.0 on. Apps released before 1.0 stop syncing at an op kind
  they don't know, and nothing in a later release can change copies
  already installed: those people have to update.

All crates in the workspace share one version.

## Where releases are built

On a maintainer's Mac. Nothing runs on GitHub Actions or any other hosted
or paid service: there are no workflows in `.github/`, and checks and
builds run locally (`scripts/check.sh`, `scripts/release.sh`). GitHub
only hosts the code, the release files and Dependabot's update pull
requests, which are free; each such pull request is checked with
`scripts/check.sh` before it is merged.

`scripts/release.sh` needs, already installed (it never installs
anything): Rust with the `wasm32-unknown-unknown` target, `cargo-deny`,
`reuse` for the licence check (`pip install "reuse[charset-normalizer]"`),
`node` to check the web client's syntax, and `gh` to publish. It runs
`scripts/check.sh --strict`, which fails when one of them is missing. For each platform:

| Target | Needs |
| --- | --- |
| `aarch64-apple-darwin` | Xcode's command line tools (the Mac's own target) |
| `x86_64-apple-darwin` | `rustup target add x86_64-apple-darwin` |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | the Rust target and a C cross toolchain: `cargo-zigbuild` with `zig`, or a linker set in `CARGO_TARGET_<TRIPLE>_LINKER`. Without one the script skips the target and says how to build it (or build on a Linux machine, or in a local Docker container, and package `target/release/` the same way) |

## Making a release

1. Run `scripts/release.sh --dry-run`. It builds no release; it shows which
   targets this Mac can build, writes the release notes it would use to
   `dist/notes-vX.Y.Z.md`, and warns about uncommitted changes or a
   missing tag. It also checks the HTTP API against the previous
   release (below) and freezes `docs/reference/openapi.json` as
   `docs/reference/openapi-X.Y.Z.json`, and `docs/spec/vectors.json` as
   `docs/spec/vectors-X.Y.Z.json`, to commit with the release (a test keeps
   every frozen vectors file checking with later code).
2. Move the **Unreleased** entries in `CHANGELOG.md` under a new heading
   `## [X.Y.Z] - YYYY-MM-DD`, and set `version` in the root `Cargo.toml`
   (then `cargo check` so `Cargo.lock` follows). In
   `crates/blastfurnace-proto/src/features.rs`, put X.Y.Z in place of each
   `NEXT` in `NEEDS` (`server: NEXT`, `app: Some(NEXT)`): apps and admins
   are told that number. Before 1.0, also go
   through `docs/release/1.0-CHECK.md` (or the newest such check) and
   clear its blockers.
3. Commit as "Release X.Y.Z" (with `docs/reference/openapi-X.Y.Z.json` and `docs/spec/vectors-X.Y.Z.json`) and tag it with a signed, annotated tag:

   ```bash
   git tag -s vX.Y.Z -m "Blastfurnace X.Y.Z"
   ```

4. Run `scripts/release.sh` on the tagged commit. It runs
   `scripts/check.sh --strict` (skip it with `--skip-check` if you just ran it),
   builds the web client's WebAssembly and then
   `cargo build --locked --release` of `blastfurnace-server` and
   `blastfurnace-cli` for each target it can, with `-j2` (`JOBS` changes
   it; `CARGO_TARGET_DIR` is honoured). It writes to `dist/` (ignored by
   git):
   - `blastfurnace-vX.Y.Z-<target>.tar.gz`, each with both programs,
     `LICENSE`, `LICENSES/`, `README.md`, `CHANGELOG.md` and
     `web/blastfurnace.wasm`, and its `.sha256`;
   - `blastfurnace-web-vX.Y.Z.wasm` and its `.sha256` (the module is the
     same on every platform; the Homebrew formula installs it);
   - `SHA256SUMS` for all of them;
   - `blastfurnace-vX.Y.Z-<target>.cdx.json`, what the programs in that
     archive are made of, and `provenance-vX.Y.Z.json`, where every file
     came from (below), with `SHA256SUMS.sig` and `provenance-vX.Y.Z.json.sig`
     when `RELEASE_KEY` is set;
   - `notes-vX.Y.Z.md`, the changelog's section for the version.

   It doesn't tag, push or publish anything. It ends by printing the
   commands for the rest.
5. Push the commit and the tag to GitHub (and to the Gitea mirror).
6. Publish with the `gh release create` command the script printed: the
   archives, their sums, the WebAssembly module and `SHA256SUMS`, titled
   "Blastfurnace X.Y.Z", notes from the changelog, `--prerelease` for
   0.x. Add any security advisory to the notes.
7. Update the Homebrew formula (below).

## What a release is made of, and where it came from

`scripts/release-records.mjs` makes both on the maintainer's Mac, from what
cargo and git say (`node`, no other tool, nothing sent anywhere):

- **SBOM**, one for each archive: a CycloneDX 1.6 list of every crate with
  its version, licence, the SHA-256 `Cargo.lock` holds it to, and what
  needs what. `required` parts are linked into the programs; `excluded`
  ones only help to build them. Crates that carry C code (SQLCipher,
  AWS-LC, zstd) have a `cargo:links` property. Give it to any scanner that
  reads CycloneDX to learn of advisories after a release; the same commit
  gives the same list.
- **Provenance**: an [in-toto](https://in-toto.io) statement with
  [SLSA 1.0](https://slsa.dev/spec/v1.0/provenance) provenance naming each
  file's SHA-256, the commit, the tag, `Cargo.lock` and the Rust version.
  It is only written from a clean checkout of the tag.

The statement and `SHA256SUMS` are signed with the release key
(`RELEASE_KEY=<path> scripts/release.sh`), an SSH Ed25519 key kept by the
maintainer and used for nothing else. The keys that count are listed in
`docs/release/allowed_signers`. To check a download:

```bash
gh release download vX.Y.Z -R richardnorthcott/blastfurnace -D files
scripts/verify-release.sh files vX.Y.Z
```

What this proves: the files are the ones the holder of the key signed, and
they say which commit they came from. No independent service watched the
build, so in SLSA's terms it is build level 1. Anyone can rebuild from the
tag with `cargo build --locked --release` and compare how it behaves; the
bytes aren't promised to be the same on another machine.

A release key that is lost or leaked: take its line out of
`allowed_signers` (or give it `valid-before`), add the new one, and say so
in the changelog and in a security advisory.

## The HTTP API between releases

`docs/reference/openapi.json` is the server's OpenAPI description, made
from its code (see [docs/reference/README.md](reference/README.md)).
Before it builds anything, `scripts/release.sh`:

1. checks the description is what the code makes;
2. compares it with the newest earlier `docs/reference/openapi-*.json`
   (`blastfurnace-conformance --openapi-diff OLD NEW`) and stops if the
   API breaks: a path or method removed, a new required parameter or
   request field, an answer field removed, a type changed, or auth
   tightened. Additions pass. For a version allowed to break the API (a
   major version, or a minor one before 1.0), run it with
   `--allow-breaking` and list the breaks under "Changed" in the
   changelog;
3. freezes the description as `docs/reference/openapi-X.Y.Z.json`, or,
   if that file is already there, stops when it no longer matches.

The tests (`cargo test -p blastfurnace-conformance --test openapi`, in
`scripts/check.sh`) list the same breaks while you work, failing on them
from 1.0 unless `BLASTFURNACE_ALLOW_BREAKING=1`, and call a sample of
the described routes on a live reference server.

## Homebrew

The formula in `richardnorthcott/homebrew-tap` builds from the source
archive of the tag; `packaging/homebrew/blastfurnace.rb` keeps a copy. The
tap has no CI either. On the Mac:

1. In the formula set `url` to
   `https://github.com/richardnorthcott/blastfurnace/archive/refs/tags/vX.Y.Z.tar.gz`
   and `sha256` to that archive's checksum
   (`curl -sL <url> | shasum -a 256`), and the `web` resource to the
   release's `blastfurnace-web-vX.Y.Z.wasm` with the checksum from its
   `.sha256` (Homebrew's Rust can't build WebAssembly, so the formula
   installs the released module into `share/blastfurnace/web`, where the
   server looks for it). Copy the result to
   `packaging/homebrew/blastfurnace.rb` here.
2. Check it locally:

   ```bash
   brew install --build-from-source ./Formula/blastfurnace.rb
   brew test blastfurnace
   brew audit --strict blastfurnace
   ```

3. Commit and push to the tap.

Bottles are optional. Without them `brew install` builds from source,
which needs Rust and takes some minutes. To offer them, build them
locally (`brew install --build-bottle`, then `brew bottle --json
blastfurnace`), upload the bottle files to the GitHub release, and add the
`bottle do … end` block `brew bottle --merge --write` makes, with
`root_url` set to the release's download address. Each bottle is built on
the macOS version and architecture it is for, so a Mac that isn't there
simply gets a source build.
