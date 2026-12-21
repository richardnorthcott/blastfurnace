#!/bin/sh
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
#
# A stand-in for `docker`, for trying sandboxes on a node without Docker:
#   blastfurnace worker sandbox=docker sandbox_bin=scripts/fake-container.sh \
#     sandbox_image=any sandbox_command='…'   (debug builds only)
#
# IT ISOLATES NOTHING. Each "container" is a folder under $TMPDIR, and its
# commands run there as you, with HOME set to that folder.
set -eu
root="${TMPDIR:-/tmp}/blastfurnace-fake-containers"
mkdir -p "$root"
cmd="${1:-}"; [ $# -gt 0 ] && shift
case "$cmd" in
  --version|version) echo "fake-container 1 (isolates nothing)"; exit 0 ;;
  info) echo "fake"; exit 0 ;;
  run)
    name=""; labels=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --name) name="$2"; shift 2 ;;
        --name=*) name="${1#--name=}"; shift ;;
        --label) labels="$labels $2"; shift 2 ;;
        --label=*) labels="$labels ${1#--label=}"; shift ;;
        -d|--detach|--rm|--init|--read-only|-i) shift ;;
        --*=*) shift ;;
        --*) shift 2 ;;
        *) break ;;
      esac
    done
    [ -n "$name" ] || { echo "no --name" >&2; exit 2; }
    mkdir -p "$root/$name/home"
    echo "$labels" > "$root/$name/labels"
    echo running > "$root/$name/state"
    echo "$name"
    ;;
  exec)
    while [ $# -gt 0 ]; do
      case "$1" in
        -i|--interactive|-d|--detach) shift ;;
        -e|--env|-u|--user|-w|--workdir) shift 2 ;;
        --*=*) shift ;;
        *) break ;;
      esac
    done
    name="$1"; shift
    [ -d "$root/$name" ] || { echo "No such container: $name" >&2; exit 1; }
    cd "$root/$name/home"
    # A real container has /tmp/home; here it is this one's folder.
    n=$#
    while [ "$n" -gt 0 ]; do
      a="$(printf '%s' "$1" | sed "s|/tmp/home|$root/$name/home|g")"
      shift
      set -- "$@" "$a"
      n=$((n - 1))
    done
    HOME="$root/$name/home" exec "$@"
    ;;
  inspect)
    for n in "$@"; do case "$n" in -*) ;; *) name="$n" ;; esac; done
    if [ -d "$root/${name:-none}" ]; then cat "$root/$name/state"; else echo "No such object" >&2; exit 1; fi
    ;;
  ps)
    for d in "$root"/*/; do [ -d "$d" ] && basename "$d"; done
    exit 0
    ;;
  rm|kill|stop)
    for n in "$@"; do case "$n" in -*) ;; *) rm -rf "${root:?}/$n" ;; esac; done
    ;;
  *) echo "fake-container: $cmd isn't faked" >&2; exit 2 ;;
esac
