#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
"""Checks docs/GUARANTEES.md: every test it names exists and runs, every
file is there, ids are used once, and each promise has a test or a gap."""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = ROOT / "docs" / "GUARANTEES.md"
LINK = re.compile(r"\[(`?)([^\]`]+)`?\]\(([^)]+)\)")


def test_in(path, name):
    """None when `name` is a test in `path` that runs, else what's wrong."""
    lines = path.read_text(encoding="utf-8").splitlines()
    for i, line in enumerate(lines):
        if not re.match(rf"\s*(pub(\([a-z]+\))? )?(async )?fn {re.escape(name)}\(", line):
            continue
        attrs = []
        while i > 0 and lines[i - 1].strip().startswith(("#[", "///")):
            i -= 1
            attrs.append(lines[i].strip())
        if any(a.startswith("#[ignore") for a in attrs):
            return "is ignored"
        if any(re.match(r"#\[(tokio::)?test\b", a) for a in attrs):
            return None
        return "isn't a test"
    return "doesn't exist"


def main():
    wrong, seen, tests = [], set(), 0
    for n, line in enumerate(PAGE.read_text(encoding="utf-8").splitlines(), 1):
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if not line.startswith("|") or cells[0] == "Id" or set(cells[0]) <= set("- "):
            continue
        say = lambda what: wrong.append(f"{PAGE.name}:{n}: {what}")  # noqa: E731
        # An empty last cell ends in "| |", which strip("|") leaves as one.
        cells += [""] * (5 - len(cells))
        if len(cells) != 5 or not re.fullmatch(r"[A-Z]{3}-\d+", cells[0]):
            say("a row is: id (ABC-1), promise, kept by, tests, gap")
            continue
        gid, promise, kept, proved, gap = cells
        if gid in seen:
            say(f"{gid} is used twice")
        seen.add(gid)
        if not promise:
            say(f"{gid} promises nothing")
        named = LINK.findall(proved)
        if not named and not gap:
            say(f"{gid} has neither a test nor a gap")
        if named and not kept:
            say(f"{gid} doesn't say what keeps it")
        if LINK.sub("", proved).strip(" ,"):
            say(f"{gid}: write each test as [`name`](its file)")
        for _, _, to in LINK.findall(kept):
            if not (PAGE.parent / to).exists():
                say(f"{gid}: {to} isn't there")
        for _, name, to in named:
            tests += 1
            path = PAGE.parent / to
            bad = test_in(path, name) if path.is_file() else "doesn't exist"
            if bad:
                say(f"{gid}: the test {name} {bad} in {to}")
    if not seen:
        wrong.append(f"{PAGE.name}: no promises found")
    for w in wrong:
        print(w, file=sys.stderr)
    if wrong:
        return 1
    print(f"{len(seen)} promises, {tests} named tests, all there.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
