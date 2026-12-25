#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
#
# Builds the real programs and tries them together: starts a fresh server,
# checks it waits for setup (registration refused, setup token in a 0600
# file), sets it up with the token through the command line client, makes
# a space and a post, reads the post back after restarting the server, has
# a worker do a run in a working copy, makes and restores a backup, and runs the conformance suite
# against a second fresh server set up by the suite itself. Everything stays
# on this machine (127.0.0.1) and in a temporary folder that is deleted at
# the end.
#
#   scripts/smoke.sh              debug build
#   scripts/smoke.sh --release    release build, as people install it
#
# JOBS (default 2) sets cargo's -j; PORT picks the server's port.
set -eu
cd "$(dirname "$0")/.."
JOBS="${JOBS:-2}"
PORT="${PORT:-$((20000 + $$ % 20000))}"
PROFILE=debug
FLAG=
case "${1:-}" in
    "") ;;
    --release) PROFILE=release FLAG=--release ;;
    *) echo "usage: scripts/smoke.sh [--release]" >&2; exit 2 ;;
esac

# shellcheck disable=SC2086 # FLAG is empty or one word
cargo build -j "$JOBS" --locked $FLAG \
    -p blastfurnace-server -p blastfurnace-cli -p blastfurnace-conformance
BIN="${CARGO_TARGET_DIR:-target}/$PROFILE"
URL="http://127.0.0.1:$PORT"
DIR="$(mktemp -d)"
PID=

stop() {
    [ -n "$PID" ] || return 0
    kill "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
    PID=
}
finish() {
    code=$?
    stop
    if [ "$code" != 0 ]; then
        echo "The smoke test failed. The end of the server's output:" >&2
        tail -n 40 "$DIR/server.log" >&2 2>/dev/null || true
    fi
    rm -rf "$DIR"
    exit "$code"
}
trap finish EXIT
trap 'exit 130' INT TERM

start() {
    "$BIN/blastfurnace-server" --data "${DATA:-$DIR/server}" serve --listen "127.0.0.1:$PORT" \
        --open-registration --no-bonjour --tailscale off >>"$DIR/server.log" 2>&1 &
    PID=$!
    tries=0
    until curl -fsS "$URL/.well-known/blastfurnace" >"$DIR/hello.json" 2>/dev/null; do
        kill -0 "$PID" 2>/dev/null || { echo "the server stopped" >&2; exit 1; }
        tries=$((tries + 1))
        [ "$tries" -lt 120 ] || { echo "no answer from $URL in a minute" >&2; exit 1; }
        sleep 0.5
    done
    # Another program on this port would answer too; ours must still run.
    kill -0 "$PID"
}
bf() { BLASTFURNACE_HOME="$DIR/client" "$BIN/blastfurnace" "$@"; }

"$BIN/blastfurnace-server" --version
"$BIN/blastfurnace" --version
start
# A fresh server waits for setup: it says so, refuses registration, and
# keeps its setup token in a file only its owner reads.
grep -q '"needed":true' "$DIR/hello.json" || { echo "a fresh server didn't say it needs setup" >&2; exit 1; }
if BLASTFURNACE_PASSWORD="smoke test only $$" bf register server="$URL" handle=early name=Early >"$DIR/early.json" 2>&1; then
    echo "a fresh server let someone register without the setup token" >&2
    exit 1
fi
grep -q setup_required "$DIR/early.json" || { echo "the refusal didn't say setup_required" >&2; cat "$DIR/early.json" >&2; exit 1; }
TOKEN_FILE="$DIR/server/setup-token"
[ "$(ls -l "$TOKEN_FILE" | cut -c1-10)" = "-rw-------" ] || { echo "setup-token isn't 0600" >&2; ls -l "$TOKEN_FILE" >&2; exit 1; }
grep -q "setup token.*$(cat "$TOKEN_FILE")" "$DIR/server.log" || { echo "the server didn't print its setup token" >&2; exit 1; }
rm -rf "$DIR/client"
BLASTFURNACE_PASSWORD="smoke test only $$" bf register server="$URL" handle=smoke name=Smoke \
    setup_token="$(cat "$TOKEN_FILE")" >"$DIR/reg.json"
grep -q '"admin": *true' "$DIR/reg.json" || { echo "the setup token didn't make an admin" >&2; cat "$DIR/reg.json" >&2; exit 1; }
[ ! -e "$TOKEN_FILE" ] || { echo "setup-token is still there after setup" >&2; exit 1; }
echo "A fresh server waits for setup; its setup token made the first admin."
bf create_space name=Smoke >"$DIR/space.json"
SPACE="$(grep -o 's_[A-Za-z0-9_-]*' "$DIR/space.json" | head -n 1)"
[ -n "$SPACE" ] || { echo "create_space answered no space" >&2; cat "$DIR/space.json" >&2; exit 1; }
bf post space="$SPACE" title="Smoke test" body="Written by scripts/smoke.sh" >/dev/null
bf sync >/dev/null

stop
start
# A second, empty device: what it finds came from the restarted server.
rm -rf "$DIR/client"
BLASTFURNACE_PASSWORD="smoke test only $$" bf sign_in server="$URL" handle=smoke >/dev/null
bf sync >/dev/null
bf find query=Smoke >"$DIR/found.json"
grep -q "Smoke test" "$DIR/found.json" || {
    echo "the post wasn't there after a restart" >&2
    cat "$DIR/found.json" >&2
    exit 1
}
echo "A post written before a restart is there after it."

# A worker's command works in a copy of its own (feature worktrees), and
# its commit comes back as a branch.
REPO="$DIR/repo"
gitr() { git -C "$REPO" -c user.name=Smoke -c user.email=smoke@example.invalid "$@"; }
git init -q "$REPO"
gitr commit -q --allow-empty -m First
BLASTFURNACE_PASSWORD="smoke test only $$" BLASTFURNACE_HOME="$DIR/agent" "$BIN/blastfurnace" \
    register server="$URL" handle=smith name=Smith agent=true >/dev/null
bf sync >/dev/null
bf add_member space="$SPACE" handle=smith role=agent >/dev/null
# Where nothing better is installed (Linux without bubblewrap), none will do.
bf isolation_set allow_none=true minimum=none >/dev/null
printf '{"repos": {"%s": "%s"}}' "$SPACE" "$REPO" >"$DIR/client/worktrees.json"
bf offer_node name=Smoke runners='["shell"]' >/dev/null
bf agent_start space="$SPACE" ask="Fix it" agents='["smith"]' node=here >"$DIR/run.json"
bf worker name=Smoke once=true min_isolation=none command='cat >/dev/null; echo fixed > fix.txt; git add fix.txt; git -c user.name=S -c user.email=s@example.invalid commit -qm Fixed; echo Done' 2>"$DIR/worker.log"
BRANCH="$(gitr for-each-ref --format='%(refname:short)' refs/heads/blastfurnace/)"
[ "$(gitr show "$BRANCH:fix.txt")" = fixed ] && [ ! -e "$REPO/fix.txt" ] || {
    echo "the worker's commit isn't on a branch of its own" >&2
    cat "$DIR/worker.log" "$DIR/run.json" >&2
    exit 1
}
# With its quote: an event's id may have "r_" in it too.
RUN="$(grep -o '"r_[A-Za-z0-9_-]*' "$DIR/run.json" | head -n 1 | tr -d '"')"
if bf worktree_remove run="$RUN" >"$DIR/remove.json" 2>&1; then
    echo "a copy with work in it was removed" >&2
    exit 1
fi
grep -q '"unpushed"' "$DIR/remove.json" || { echo "the refusal didn't say what would be lost" >&2; cat "$DIR/remove.json" >&2; exit 1; }
gitr merge -q "$BRANCH"
bf worktree_remove run="$RUN" >/dev/null
echo "A worker's run worked in a copy of its own, and its work came back."

# An agent's command asks for a secret, a person answers on their own
# device, and what the command prints of it comes back without it (feature
# agents.secret_requests).
SECRET="smoke-$$-kP7wQ2xZ9"
bf agent_start space="$SPACE" ask="Deploy it" agents='["smith"]' node=here >"$DIR/run.json"
bf worker name=Smoke once=true min_isolation=none command='cat >/dev/null; cd "$BLASTFURNACE_SECRETS"; echo "To deploy" >DEPLOY_KEY.ask; n=0; until [ -e DEPLOY_KEY ] || [ $n -gt 60 ]; do sleep 1; n=$((n+1)); done; echo "Used $(cat DEPLOY_KEY) of $(wc -c <DEPLOY_KEY) bytes"' 2>"$DIR/worker.log" &
WORKER=$!
REQUEST=
for _ in $(seq 60); do
    REQUEST="$(bf secret_requests state=pending | grep -o '"sr_[0-9a-f]*' | head -n 1 | tr -d '"')" || true
    [ -z "$REQUEST" ] || break
    sleep 1
done
[ -n "$REQUEST" ] || { echo "the agent's request for a secret didn't come" >&2; cat "$DIR/worker.log" >&2; exit 1; }
printf '%s' "$SECRET" | bf secret_answer request="$REQUEST" >/dev/null
wait "$WORKER"
bf sync >/dev/null
bf find query="private value removed" >"$DIR/found.json"
grep -q "of ${#SECRET} bytes" "$DIR/found.json" || {
    echo "the agent's answer didn't come, or had the wrong value" >&2
    cat "$DIR/found.json" "$DIR/worker.log" >&2
    exit 1
}
if grep -rqF "$SECRET" "$DIR"; then
    echo "the secret was left in a file:" >&2
    grep -rlF "$SECRET" "$DIR" >&2
    exit 1
fi
echo "An agent got a secret from a person, and it was left nowhere."

"$BIN/blastfurnace-conformance" --server "$URL"

DATA="$DIR/server"
# A backup of the running server, under a key of its own, that can be
# restored; and the server's own key moved out of its folder.
"$BIN/blastfurnace-server" backup new-key --key "file:$DIR/keys/backup" >/dev/null
BACKUP="$("$BIN/blastfurnace-server" --data "$DATA" backup make --to "$DIR/backups" --key "file:$DIR/keys/backup" --same-disk)"
"$BIN/blastfurnace-server" --data "$DATA" backup verify "$BACKUP" --key "file:$DIR/keys/backup" >/dev/null
stop
"$BIN/blastfurnace-server" --data "$DATA" key move --to "file:$DIR/keys/server" --new-key >/dev/null
[ ! -e "$DATA/db.key" ]
"$BIN/blastfurnace-server" --data "$DATA" audit-verify >/dev/null
"$BIN/blastfurnace-server" --data "$DIR/restored" --db-key "file:$DIR/keys/restored" backup restore "$BACKUP" --key "file:$DIR/keys/backup" >/dev/null
"$BIN/blastfurnace-server" --data "$DIR/restored" user list | grep -q smith
echo "A backup made while the server ran was checked and restored, and the key moved."

# The suite on a fresh server, set up with its token as an operator would.
DATA="$DIR/fresh"
start
"$BIN/blastfurnace-conformance" --server "$URL" --setup-token "$DATA/setup-token"
echo "Smoke test passed."
