#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
#
# Every check a change must pass, run locally before pushing (there is no
# hosted CI). Stops at the first failure.
#
#   scripts/check.sh            all checks
#   scripts/check.sh --quick    fmt, clippy, generated docs and REUSE only
#
# JOBS (default 2) sets cargo's -j; THREADS (default 2) the test threads.
# Needs cargo-deny and reuse (pip install "reuse[charset-normalizer]") on
# PATH; a missing one is reported and skipped, never installed.
set -eu
cd "$(dirname "$0")/.."
JOBS="${JOBS:-2}"
THREADS="${THREADS:-2}"
QUICK=0
[ "${1:-}" = "--quick" ] && QUICK=1

step() { printf '\n== %s\n' "$*"; }

step "rustfmt"
cargo fmt --all --check

step "clippy"
cargo clippy -j "$JOBS" --workspace --all-targets --locked -- -D warnings

step "generated doc sections"
if ! cargo test -j "$JOBS" --locked -p blastfurnace-client --lib generated_docs; then
    echo "Regenerate with:"
    echo "  BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs"
    exit 1
fi
if ! cargo test -j "$JOBS" --locked -p blastfurnace-conformance --test openapi openapi_json_is_current; then
    echo "docs/reference/openapi.json is stale. Regenerate it with:"
    echo "  BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi"
    exit 1
fi

step "REUSE (licence headers)"
if command -v reuse >/dev/null 2>&1; then
    python3 scripts/reuse-check.py
else
    echo "skipped: reuse isn't installed"
fi

[ "$QUICK" = 1 ] && { echo; echo "Quick checks passed."; exit 0; }

step "tests"
cargo test -j "$JOBS" --workspace --locked -- --test-threads "$THREADS"

step "cargo deny"
if command -v cargo-deny >/dev/null 2>&1; then
    cargo deny check licenses advisories bans sources
else
    echo "skipped: cargo-deny isn't installed"
fi

step "web client's WebAssembly"
if rustup target list --installed 2>/dev/null | grep -q wasm32-unknown-unknown; then
    RUSTFLAGS='--cfg getrandom_backend="custom"' \
        cargo build -j "$JOBS" --locked -p blastfurnace-wasm --target wasm32-unknown-unknown --release
else
    echo "skipped: the wasm32-unknown-unknown target isn't installed"
fi

echo
echo "All checks passed."
