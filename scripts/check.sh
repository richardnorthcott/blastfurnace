#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
#
# Every check a change must pass, run locally before pushing (there is no
# hosted CI). Stops at the first failure.
#
#   scripts/check.sh            all checks
#   scripts/check.sh --quick    fmt, clippy, generated docs, guarantees and REUSE only
#   scripts/check.sh --strict   all checks, and a skipped one is a failure
#
# JOBS (default 2) sets cargo's -j; THREADS (default 2) the test threads.
# Some checks need more than Rust: cargo-deny, reuse (pip install
# "reuse[charset-normalizer]"), node and the wasm32-unknown-unknown target.
# A missing one is skipped and listed at the end, never installed.
# docs/TESTING.md says what each check covers.
set -eu
cd "$(dirname "$0")/.."
JOBS="${JOBS:-2}"
THREADS="${THREADS:-2}"
QUICK=0
STRICT=0
case "${1:-}" in
    "") ;;
    --quick) QUICK=1 ;;
    --strict) STRICT=1 ;;
    *) echo "usage: scripts/check.sh [--quick | --strict]" >&2; exit 2 ;;
esac
SKIPPED=

step() { printf '\n== %s\n' "$*"; }
skip() { # what, why
    echo "skipped: $2"
    SKIPPED="$SKIPPED
  $1: $2"
}
# The last line: passed, or passed except for what was skipped.
finish() {
    echo
    if [ -z "$SKIPPED" ]; then
        echo "$1"
        exit 0
    fi
    echo "The checks that ran passed. Skipped:$SKIPPED"
    [ "$STRICT" = 0 ] || exit 1
    exit 0
}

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

step "guarantees (each names a test that exists)"
if command -v python3 >/dev/null 2>&1; then
    python3 scripts/guarantees-check.py
else
    skip "guarantees" "python3 isn't installed"
fi

step "REUSE (licence headers)"
if command -v reuse >/dev/null 2>&1; then
    python3 scripts/reuse-check.py
else
    skip "REUSE" "reuse isn't installed"
fi

[ "$QUICK" = 1 ] && finish "Quick checks passed."

step "scripts and web client syntax"
for f in scripts/*.sh; do sh -n "$f"; done
if command -v node >/dev/null 2>&1; then
    for f in web/*.js scripts/*.mjs; do node --check "$f"; done
else
    skip "web client syntax" "node isn't installed"
fi

step "tests"
cargo test -j "$JOBS" --workspace --locked -- --test-threads "$THREADS"
# The Reticulum carrier, and two servers over the installed Reticulum.
# RETICULUM_PYTHON is a Python that has it.
RP="$(command -v "${RETICULUM_PYTHON:-python3}" || true)"
if [ -z "$RP" ]; then
    skip "Reticulum carrier" "python3 isn't installed"
else
    "$RP" integrations/carriers/reticulum/test_carrier.py
    if "$RP" integrations/carriers/reticulum/blastfurnace-reticulum.py --check | grep -q '"state": "ready"'; then
        RETICULUM_PYTHON="$RP" cargo test -j "$JOBS" -p blastfurnace-client --test mesh --locked
    else
        skip "servers over Reticulum" "Reticulum isn't installed (pip install rns)"
    fi
fi

step "smoke test (the built server, client and conformance suite)"
scripts/smoke.sh

step "cargo deny"
if command -v cargo-deny >/dev/null 2>&1; then
    cargo deny check licenses advisories bans sources
else
    skip "cargo deny" "cargo-deny isn't installed"
fi

step "web client's WebAssembly"
if rustup target list --installed 2>/dev/null | grep -q wasm32-unknown-unknown; then
    RUSTFLAGS='--cfg getrandom_backend="custom"' \
        cargo build -j "$JOBS" --locked -p blastfurnace-wasm --target wasm32-unknown-unknown --release
else
    skip "web client's WebAssembly" "the wasm32-unknown-unknown target isn't installed"
fi

finish "All checks passed."
