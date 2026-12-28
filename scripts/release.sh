#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
#
# Builds a release on this Mac: nothing runs on GitHub Actions or any
# other paid service. It runs scripts/check.sh, builds the server and the
# CLI for every target whose toolchain is already here, builds the web
# client's WebAssembly, and puts archives, SHA-256 sums and release notes
# in dist/. It doesn't tag, push or publish: at the end it prints the
# `gh release create` command to run yourself. See docs/RELEASING.md.
#
#   scripts/release.sh               check, build and package
#   scripts/release.sh --dry-run     say what it would do; build no release
#                                    (it still checks and freezes the API)
#   scripts/release.sh --skip-check  don't run scripts/check.sh first
#   scripts/release.sh --allow-breaking
#                                    let the HTTP API break against the
#                                    previous release (a major version)
#
# Before building it freezes the API description: docs/reference/openapi.json
# is copied to docs/reference/openapi-X.Y.Z.json (commit it with the
# release), and the release stops when the API breaks against the newest
# earlier openapi-*.json (blastfurnace-conformance --openapi-diff).
#
# Beside the archives go a list of what each is made of (a CycloneDX SBOM),
# and a provenance statement: which commit, tag and tools they came from.
# RELEASE_KEY=<path to an SSH private or public key> signs that statement
# and the sums (a public key: the private one is in the ssh agent). Without
# it they are written unsigned, and the script says so. Anyone checks them
# with scripts/verify-release.sh.
#
# JOBS (default 2) sets cargo's -j; CARGO_TARGET_DIR is honoured. It never
# installs anything: a target that isn't installed is skipped and the
# command to add it is printed.
set -eu
cd "$(dirname "$0")/.."

DRY=0
CHECK=1
ALLOW_BREAKING=0
for a in "$@"; do
    case "$a" in
        --dry-run) DRY=1 ;;
        --skip-check) CHECK=0 ;;
        --allow-breaking) ALLOW_BREAKING=1 ;;
        -h | --help)
            sed -n '5,/^set -eu/p' "$0" | sed -e '/^set -eu/d' -e 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "unknown option: $a (try --help)" >&2
            exit 2
            ;;
    esac
done

JOBS="${JOBS:-2}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
DIST=dist
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)
[ -n "$VERSION" ] || { echo "no version in Cargo.toml's [workspace.package]" >&2; exit 1; }
TAG="v$VERSION"
# What new features need is told to people with the release's number.
if grep -nE '(server: |Some\()NEXT' crates/blastfurnace-proto/src/features.rs; then
    echo "put $VERSION in place of NEXT in crates/blastfurnace-proto/src/features.rs (docs/RELEASING.md)" >&2
    [ "$DRY" = 1 ] || exit 1
fi

step() { printf '\n== %s\n' "$*"; }
# Runs a command, or only shows it with --dry-run.
run() {
    if [ "$DRY" = 1 ]; then
        echo "would run: $*"
    else
        echo "+ $*"
        "$@"
    fi
}

step "Blastfurnace $VERSION ($TAG)"
if [ "$DRY" = 1 ]; then
    echo "Dry run: nothing is built; release notes are written to $DIST/."
fi
if [ -n "$(git status --porcelain 2>/dev/null)" ]; then
    echo "warning: the working tree has uncommitted changes; a release is built from a clean, tagged commit."
fi
head_tag=$(git describe --tags --exact-match 2>/dev/null || true)
if [ "$head_tag" != "$TAG" ]; then
    echo "warning: HEAD isn't tagged $TAG. Tag it yourself once this looks right:"
    echo "  git tag -s $TAG -m \"Blastfurnace $VERSION\""
fi

if [ "$CHECK" = 1 ]; then
    step "scripts/check.sh"
    run env JOBS="$JOBS" scripts/check.sh --strict
fi

step "HTTP API against the previous release"
# The description must be what the code makes (check.sh checks it too).
spec=docs/reference/openapi.json
frozen="docs/reference/openapi-$VERSION.json"
if ! cargo test -j "$JOBS" --locked -q -p blastfurnace-conformance --test openapi openapi_json_is_current >/dev/null 2>&1; then
    echo "$spec is stale or the check doesn't build. Regenerate it with" >&2
    echo "  BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi" >&2
    exit 1
fi
prev=$(ls docs/reference/openapi-*.json 2>/dev/null |
    sed -n 's|.*/openapi-\(.*\)\.json$|\1|p' |
    awk -v cur="$VERSION" '
        function key(v,  p, n, i, k) { n = split(v, p, /[.-]/); k = ""; for (i = 1; i <= 3; i++) k = k sprintf("%09d", p[i] + 0); return k }
        key($0) < key(cur) { print key($0), $0 }' |
    sort | tail -n 1 | cut -d" " -f2)
if [ -z "$prev" ]; then
    echo "no earlier docs/reference/openapi-*.json: nothing to compare with"
else
    echo "comparing $spec with docs/reference/openapi-$prev.json"
    if cargo run -j "$JOBS" --locked -q -p blastfurnace-conformance -- \
        --openapi-diff "docs/reference/openapi-$prev.json" "$spec"; then
        :
    elif [ "$ALLOW_BREAKING" = 1 ]; then
        echo "breaking changes allowed (--allow-breaking): list them under \"Changed\" in CHANGELOG.md"
    else
        echo "The HTTP API breaks against $prev. Keep the old routes and fields working," >&2
        echo "or, for a version allowed to break it (a major one, or a minor one before 1.0)," >&2
        echo "run again with --allow-breaking." >&2
        exit 1
    fi
fi
if [ -f "$frozen" ]; then
    if cmp -s "$spec" "$frozen"; then
        echo "frozen: $frozen matches $spec"
    else
        echo "$frozen differs from $spec: the API changed after it was frozen." >&2
        echo "Copy it again (cp $spec $frozen), commit, and re-tag." >&2
        exit 1
    fi
else
    cp "$spec" "$frozen"
    echo "froze:  $frozen (new: commit it with the release)"
fi

step "test vectors"
# A release's vectors are frozen beside it; the frozen_vectors test keeps
# every frozen copy checking with later code.
vfrozen="docs/spec/vectors-$VERSION.json"
if [ -f "$vfrozen" ]; then
    if cmp -s docs/spec/vectors.json "$vfrozen"; then
        echo "frozen: $vfrozen matches docs/spec/vectors.json"
    else
        echo "$vfrozen differs from docs/spec/vectors.json: vectors changed after they were frozen." >&2
        exit 1
    fi
else
    cp docs/spec/vectors.json "$vfrozen"
    echo "froze:  $vfrozen (new: commit it with the release)"
fi

step "targets"
installed=$(rustup target list --installed 2>/dev/null || true)
has_target() { printf '%s\n' "$installed" | grep -qx "$1"; }
# A Linux target needs, beyond the Rust target, a C cross toolchain for
# SQLCipher and aws-lc: a linker set in CARGO_TARGET_<TRIPLE>_LINKER, or
# cargo-zigbuild with zig.
linux_ready() {
    var="CARGO_TARGET_$(echo "$1" | tr 'a-z-' 'A-Z_')_LINKER"
    eval "linker=\${$var:-}"
    if [ -n "$linker" ] && command -v "$linker" >/dev/null 2>&1; then
        echo cargo
    elif command -v cargo-zigbuild >/dev/null 2>&1 && command -v zig >/dev/null 2>&1; then
        echo zigbuild
    fi
}
TARGETS=""
for t in aarch64-apple-darwin x86_64-apple-darwin; do
    if has_target "$t"; then
        TARGETS="$TARGETS $t:cargo"
        echo "build:  $t"
    else
        echo "skip:   $t (not installed; add it with: rustup target add $t)"
    fi
done
for t in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
    how=""
    has_target "$t" && how=$(linux_ready "$t")
    if [ -n "$how" ]; then
        TARGETS="$TARGETS $t:$how"
        echo "build:  $t (with $how)"
    else
        echo "skip:   $t (no cross toolchain here)"
        LINUX_SKIPPED=1
    fi
done
if [ "${LINUX_SKIPPED:-0}" = 1 ]; then
    cat <<EOF
        To build Linux binaries, either install a cross toolchain once:
          rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
          brew install zig && cargo install --locked cargo-zigbuild
        and run this again, or build on a Linux machine (or a local Docker
        container: docker run --rm -v "\$PWD":/src -w /src rust:1 sh -c
        'apt-get update && apt-get install -y libssl-dev pkg-config &&
        cargo build --locked --release -p blastfurnace-server -p blastfurnace-cli')
        and package target/release/ the same way.
EOF
fi
[ -n "$TARGETS" ] || { echo "no target to build" >&2; exit 1; }

step "web client's WebAssembly"
if has_target wasm32-unknown-unknown; then
    run env CARGO_BUILD_JOBS="$JOBS" scripts/build-web.sh --locked
else
    echo "The wasm32-unknown-unknown target isn't installed: rustup target add wasm32-unknown-unknown" >&2
    [ "$DRY" = 1 ] || exit 1
fi

step "build"
for tm in $TARGETS; do
    t=${tm%%:*}
    how=${tm#*:}
    if [ "$how" = zigbuild ]; then
        run cargo zigbuild -j "$JOBS" --locked --release --target "$t" -p blastfurnace-server -p blastfurnace-cli
    else
        run cargo build -j "$JOBS" --locked --release --target "$t" -p blastfurnace-server -p blastfurnace-cli
    fi
done

step "package into $DIST/"
run mkdir -p "$DIST"
for tm in $TARGETS; do
    t=${tm%%:*}
    name="blastfurnace-$TAG-$t"
    bin="$TARGET_DIR/$t/release"
    if [ "$DRY" = 1 ]; then
        echo "would pack: $DIST/$name.tar.gz ($bin/blastfurnace-server, $bin/blastfurnace, LICENSE, LICENSES, README.md, CHANGELOG.md, web/blastfurnace.wasm) and its .sha256"
        continue
    fi
    stage="$DIST/$name"
    rm -rf "$stage"
    mkdir -p "$stage/web"
    cp "$bin/blastfurnace-server" "$bin/blastfurnace" "$stage/"
    cp -R LICENSE LICENSES README.md CHANGELOG.md "$stage/"
    cp web/blastfurnace.wasm "$stage/web/"
    tar -C "$DIST" -czf "$DIST/$name.tar.gz" "$name"
    rm -rf "$stage"
    node scripts/release-records.mjs sbom "$t" "$DIST/$name.cdx.json"
    (cd "$DIST" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
    echo "packed: $DIST/$name.tar.gz"
done
# The module is the same on every platform: one copy on its own, for
# installers that build from source (the Homebrew formula).
web="blastfurnace-web-$TAG.wasm"
if [ "$DRY" = 1 ]; then
    echo "would copy: $DIST/$web and its .sha256, then write $DIST/SHA256SUMS"
else
    cp web/blastfurnace.wasm "$DIST/$web"
    (cd "$DIST" && shasum -a 256 "$web" > "$web.sha256")
    (cd "$DIST" && shasum -a 256 "blastfurnace-$TAG"-*.tar.gz "$web" > SHA256SUMS)
    (cd "$DIST" && shasum -a 256 "blastfurnace-$TAG"-*.cdx.json >> SHA256SUMS)
    echo "sums:   $DIST/SHA256SUMS"
fi

step "provenance"
prov="$DIST/provenance-$TAG.json"
rm -f "$prov" "$prov.sig" "$DIST/SHA256SUMS.sig"
if [ "$DRY" = 1 ]; then
    echo "would write: $prov, and sign it and SHA256SUMS with RELEASE_KEY (${RELEASE_KEY:-not set})"
elif [ "$head_tag" != "$TAG" ] || [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    echo "warning: no provenance: this isn't a clean checkout of $TAG, so nothing true can be said of where these files came from."
else
    node scripts/release-records.mjs provenance "$TAG" "$prov" \
        "$DIST/blastfurnace-$TAG"-*.tar.gz "$DIST/blastfurnace-$TAG"-*.cdx.json "$DIST/$web" "$DIST/SHA256SUMS"
    echo "wrote:  $prov"
    if [ -n "${RELEASE_KEY:-}" ]; then
        for f in "$prov" "$DIST/SHA256SUMS"; do
            ssh-keygen -q -Y sign -f "$RELEASE_KEY" -n blastfurnace-release "$f"
        done
        scripts/verify-release.sh "$DIST" "$TAG"
    else
        echo "warning: not signed: set RELEASE_KEY to the release key (docs/RELEASING.md)."
    fi
fi

step "release notes"
mkdir -p "$DIST"
notes="$DIST/notes-$TAG.md"
awk -v v="$VERSION" 'index($0, "## [" v "]") == 1 {f=1; next} f && /^## \[/ {exit} f' CHANGELOG.md > "$notes"
if [ ! -s "$notes" ]; then
    echo "warning: CHANGELOG.md has no \"## [$VERSION]\" section yet; using [Unreleased] for now."
    echo "Move [Unreleased] under \"## [$VERSION] - $(date +%Y-%m-%d)\" before releasing."
    awk 'index($0, "## [Unreleased]") == 1 {f=1; next} f && /^## \[/ {exit} f' CHANGELOG.md > "$notes"
fi
echo "wrote:  $notes ($(wc -l < "$notes" | tr -d ' ') lines)"

step "next steps (not run)"
pre=""
case "$TAG" in v0.*) pre=" --prerelease" ;; esac
cat <<EOF
1. Check the archives (tar -tzf $DIST/*.tar.gz) and the notes ($notes).
2. If not done yet, tag and push the tag yourself:
     git tag -s $TAG -m "Blastfurnace $VERSION" && git push origin $TAG
3. Publish the release with the files in $DIST/:
     gh release create $TAG $DIST/blastfurnace-$TAG-*.tar.gz $DIST/blastfurnace-$TAG-*.tar.gz.sha256 \\
       $DIST/blastfurnace-$TAG-*.cdx.json $DIST/$web $DIST/$web.sha256 $DIST/SHA256SUMS* $DIST/provenance-$TAG.json* \\
       --title "Blastfurnace $VERSION" --notes-file $notes$pre
4. Update the Homebrew formula (docs/RELEASING.md).
EOF
