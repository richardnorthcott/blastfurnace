#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: MIT
"""A carrier to copy: takes sealed messages to other servers through a folder
that both can write to, such as a shared drive.

The interface is in ../README.md. Options:

    folder   an absolute path, the same place for every server
    limits   what to say of the network, to see how a server behaves over one
             that is slow, costs money, or goes one way only
"""

import base64
import json
import os
import re
import secrets
import sys
import threading
import time

INTERFACE = 1

lock = threading.Lock()


def say(**line):
    with lock:
        print(json.dumps(line), flush=True)


def deliver(folder, line, limits):
    """Put a message in the other server's box; answers why not."""
    if limits.get("direction") == "receive":
        return "this end only receives"
    to = str(line.get("to"))
    # Addresses come from other servers. Never use one as a path unchecked.
    if not re.fullmatch("[0-9a-f]{32}", to):
        return "not an address"
    box = os.path.join(folder, to)
    if not os.path.isdir(box):
        return "nobody has that address"
    name = os.path.join(box, "%d-%s" % (time.time_ns(), secrets.token_hex(4)))
    try:
        with open(name + ".part", "wb") as f:
            f.write(base64.b64decode(line["data"]))
        os.replace(name + ".part", name + ".msg")
    except (OSError, ValueError, KeyError) as e:
        return str(e)


def watch(box, limits):
    """Hand over what arrives in this server's box."""
    while True:
        for name in sorted(os.listdir(box)):
            if name.endswith(".msg"):
                path = os.path.join(box, name)
                with open(path, "rb") as f:
                    data = f.read(limits["max"] + 1)
                os.remove(path)
                if len(data) <= limits["max"]:
                    say(**{"is": "got", "data": base64.b64encode(data).decode()})
        time.sleep(0.1)


def start(line):
    """Get going. Answers the folder and the limits, or raises ValueError."""
    if line.get("v") != INTERFACE:
        raise ValueError("this carrier speaks version %d of the interface" % INTERFACE)
    options = line.get("options") or {}
    folder = options.get("folder")
    if not (isinstance(folder, str) and os.path.isabs(folder)):
        raise ValueError("the option folder must be an absolute path")
    limits = dict(options.get("limits") or {})
    limits["max"] = min(limits.get("max", line["max"]), line["max"])
    ready = {"is": "ready", "v": INTERFACE, "lib": "example", "limits": limits}
    if limits.get("direction") != "send":
        # The address must stay the same, so ask the server to keep it.
        me = line.get("keep") or secrets.token_hex(16)
        box = os.path.join(folder, me)
        os.makedirs(box, exist_ok=True)
        ready.update(address=me, keep=me)
        threading.Thread(target=watch, args=(box, limits), daemon=True).start()
    say(**ready)
    return folder, limits


def main():
    if "--check" in sys.argv[1:]:
        # This one needs nothing but Python.
        say(**{"is": "check", "state": "ready", "version": None})
        return 0
    network = None
    for text in sys.stdin:
        try:
            line = json.loads(text)
            do = line.get("do")
        except (ValueError, AttributeError):
            continue
        if do == "start" and network is None:
            try:
                network = start(line)
            except (ValueError, OSError) as e:
                say(**{"is": "no", "why": str(e)})
                return 1
        elif do == "send" and network:
            why = deliver(network[0], line, network[1])
            if why:
                say(**{"is": "failed", "id": line.get("id"), "why": why})
            else:
                say(**{"is": "sent", "id": line.get("id")})
    return 0


if __name__ == "__main__":
    sys.exit(main())
