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

4. Push the commit and the tag. CI builds the release binaries from the
   tag; attach them, with their SHA-256 sums and signatures, to the
   release.
5. Write release notes from the changelog entry. Mention any security
   fixes, with the advisory.

Builds use `Cargo.lock` as committed (`cargo build --locked`) so anyone can
rebuild a release from its tag.
