#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
"""Run `reuse lint` and fail on anything except one known tool gap.

The client-side licence is "GPL-3.0-or-later WITH
AdditionRef-Blastfurnace-app-store-exception". AdditionRef- is how SPDX
names a custom exception, but the reuse tool only accepts custom names that
start with LicenseRef-, so it reports our exception text as a "bad licence".
Everything else reuse checks must pass.
"""
import json
import subprocess
import sys

ALLOWED_BAD = {"AdditionRef-Blastfurnace-app-store-exception"}

out = subprocess.run(["reuse", "lint", "--json"], capture_output=True, text=True)
report = json.loads(out.stdout)
problems = {}
for kind, items in report["non_compliant"].items():
    if not items:
        continue
    if kind == "bad_licenses":
        items = [i for i in items if i not in ALLOWED_BAD]
    if items:
        problems[kind] = items

if problems:
    subprocess.run(["reuse", "lint"])
    print("\nREUSE problems:", json.dumps(problems, indent=2))
    sys.exit(1)
print(f"REUSE: {report['summary']['files_total']} files, all with copyright and licence information.")
