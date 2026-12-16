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

All crates in the workspace share one version.

## Making a release

1. Make sure `main` is green in CI.
2. Move the **Unreleased** entries in `CHANGELOG.md` under a new heading
   with the version and date, and set `version` in the root `Cargo.toml`.
3. Commit as "Release x.y.z" and tag it with a signed, annotated tag:

   ```bash
   git tag -s vX.Y.Z -m "Blastfurnace X.Y.Z"
   ```

4. Push the commit and the tag to GitHub (and to the Gitea mirror).
5. The `Release` workflow builds the server and CLI for macOS and Linux
   (Apple silicon, Intel, x86-64 and Arm Linux) and publishes them, with
   SHA-256 sums and build provenance, as a GitHub release whose notes come
   from the changelog entry. Each archive has the web client's WebAssembly
   in `web/`, and the release also carries it on its own as
   `blastfurnace-web-vX.Y.Z.wasm`. Add any security advisory to the notes.
6. Update the Homebrew formula in `richardnorthcott/homebrew-tap` through a
   pull request: set `url` to the tag's source archive and `sha256` to its
   checksum, and the `web` resource to the release's
   `blastfurnace-web-vX.Y.Z.wasm` and its checksum (Homebrew's Rust can't
   build WebAssembly, so the formula installs the released module into
   `share/blastfurnace/web`, where the server looks for it). The tap's CI
   builds bottles; label the pull request `pr-pull` to publish them.
   `packaging/homebrew/blastfurnace.rb` keeps a copy.

Builds use `Cargo.lock` as committed (`cargo build --locked`) so anyone can
rebuild a release from its tag.
