#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
#
# Checks release files: that a maintainer signed the provenance statement
# and the sums, and that the files are the ones they name.
#
#   scripts/verify-release.sh FOLDER vX.Y.Z
#
# FOLDER holds the files downloaded from the release: provenance-vX.Y.Z.json
# and its .sig, SHA256SUMS and its .sig, and the archives to check. The
# maintainers' keys are in docs/release/allowed_signers: take this script
# and that file from the repository, not from the release you are checking.
set -eu
[ $# = 2 ] || { sed -n '8,14p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
here=$(cd "$(dirname "$0")/.." && pwd)
keys="$here/docs/release/allowed_signers"
cd "$1"
for f in "provenance-$2.json" SHA256SUMS; do
    who=$(ssh-keygen -Y find-principals -f "$keys" -s "$f.sig") || {
        echo "NOT SIGNED by a maintainer: $f" >&2
        exit 1
    }
    ssh-keygen -Y verify -f "$keys" -I "$who" -n blastfurnace-release -s "$f.sig" < "$f"
done
grep -q "\"refs/tags/$2\"" "provenance-$2.json" || {
    echo "The provenance is for another version than $2" >&2
    exit 1
}
# Every file here that the signed sums name (coreutils and macOS differ).
n=0
while read -r sum name; do
    name=${name#\*}
    [ -f "$name" ] || continue
    if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$name"); else got=$(shasum -a 256 "$name"); fi
    [ "${got%% *}" = "$sum" ] || { echo "DIFFERENT: $name" >&2; exit 1; }
    echo "ok: $name"
    n=$((n + 1))
done < SHA256SUMS
[ "$n" -gt 0 ] || { echo "None of the release's files are in $1" >&2; exit 1; }
sed -n 's/.*"gitCommit": *"\([0-9a-f]*\)".*/built from commit \1/p' "provenance-$2.json"
