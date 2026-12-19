#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Builds the web client's signing module into web/blastfurnace.wasm.
# Needs the wasm32-unknown-unknown target: rustup target add wasm32-unknown-unknown
# Then serve it with BLASTFURNACE_WEB_DIR=web, or copy it to the server's
# data folder under web/, or to share/blastfurnace/web next to the program.
set -eu
cd "$(dirname "$0")/.."
RUSTFLAGS='--cfg getrandom_backend="custom"' \
  cargo build -p blastfurnace-wasm --target wasm32-unknown-unknown --release "$@"
cp "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/blastfurnace_wasm.wasm" web/blastfurnace.wasm
ls -l web/blastfurnace.wasm
