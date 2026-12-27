#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: MIT
"""Carries a Blastfurnace server's sealed messages over Reticulum.

This is a carrier: a Blastfurnace server starts it and talks to it in lines of
JSON, listed in ../README.md. It uses the Reticulum that is installed on the computer
(https://reticulum.network, `pip install rns`) through its public API, and
contains none of it.

Everything it is given to carry is sealed already: it never sees a message,
a key of the server's, or which server a message is from. It ends when its
standard input does.
"""

import base64
import json
import os
import queue
import re
import sys
import threading
import time

VERSION = 1
# 1.6.1 is the first release whose traffic today's Reticulum networks accept.
OLDEST = (1, 6, 1)
# The next major version may change the API.
BEFORE = (2,)
LARGEST = 1 << 20
# Over radio: the largest message, and a usual speed of LoRa.
LARGEST_SLOW = 32 * 1024
BITS_SLOW = 1200
# Messages waiting for one server, servers written to, and links from others.
WAITING = 64
PEERS = 256
LINKS = 64
# Seconds a link may be without a message before it is closed.
IDLE_OUT = 120
IDLE_IN = 1200


class Pace:
    """How long things may take, in seconds: longer over radio."""

    def __init__(self, slow):
        self.slow = slow
        self.path = 120 if slow else 20
        self.link = 180 if slow else 30
        self.message = 3600 if slow else 600
        self.announce = 6 * 3600 if slow else 1800


def check():
    """What is installed: `{state, version, why, python}`. Doesn't load it."""
    out = {"is": "check", "state": "missing", "version": None,
           "python": "%d.%d.%d" % sys.version_info[:3]}
    try:
        from importlib import metadata
        out["version"] = metadata.version("rns")
    except Exception:
        out["why"] = "Reticulum isn't installed (pip install rns)"
        return out
    # "1.6.10rc1" is 1.6.10.
    parts = re.match(r"\d+(?:\.\d+)*", out["version"])
    found = tuple(int(n) for n in parts.group().split(".")) if parts else (0,)
    wanted = ".".join(map(str, OLDEST))
    if found < OLDEST:
        out["state"] = "old"
        out["why"] = ("Reticulum %s is too old: %s or later is needed "
                      "(pip install --upgrade rns)" % (out["version"], wanted))
    elif found >= BEFORE:
        out["state"] = "new"
        out["why"] = ("Reticulum %s is newer than this carrier knows: it works with "
                      "%s up to, but not including, %s.0" % (out["version"], wanted, BEFORE[0]))
    else:
        out["state"] = "ready"
    return out


class Failed(Exception):
    pass


class Way:
    """A link of ours to another server, and whether it is open."""

    def __init__(self, rns, there):
        self.open = False
        self.changed = threading.Event()
        self.link = rns.Link(there, established_callback=self.came, closed_callback=self.went)

    def came(self, _):
        self.open = True
        self.changed.set()

    def went(self, _):
        self.open = False
        self.changed.set()

    def close(self):
        self.open = False
        self.link.teardown()


class Carrier:
    def __init__(self, out):
        self.out = out
        self.lock = threading.Lock()
        self.peers = {}
        self.incoming = {}

    def say(self, **line):
        text = json.dumps(line)
        with self.lock:
            try:
                self.out.write(text + "\n")
                self.out.flush()
            except (OSError, ValueError):
                pass  # The server has gone; standard input ends too.

    # Starting

    def start(self, line):
        import RNS
        self.rns = RNS
        options = line.get("options") or {}
        self.pace = Pace(options.get("slow") is True)
        largest = LARGEST_SLOW if self.pace.slow else LARGEST
        self.max = min(int(line.get("max") or largest), largest)
        connect, listen = (places(options, name) for name in ("connect", "listen"))
        if connect or listen:
            home = line["dir"]
            os.makedirs(home, mode=0o700, exist_ok=True)
            with open(os.path.join(home, "config"), "w") as f:
                f.write(config(connect, listen))
            RNS.Reticulum(configdir=home, loglevel=RNS.LOG_WARNING)
        else:
            try:
                RNS.Reticulum(loglevel=RNS.LOG_WARNING, require_shared_instance=True)
            except Exception as e:
                raise Failed("Reticulum isn't running on this computer: start rnsd, or give "
                             "a node to connect to or an address to listen at (%s)" % e)
        made = {}
        if line.get("keep"):
            self.identity = RNS.Identity.from_bytes(bytes.fromhex(line["keep"]))
            if self.identity is None:
                raise Failed("what was kept isn't a Reticulum identity")
        else:
            self.identity = RNS.Identity()
            made["keep"] = self.identity.get_private_key().hex()
        self.here = RNS.Destination(self.identity, RNS.Destination.IN,
                                    RNS.Destination.SINGLE, "blastfurnace", "mesh")
        self.here.set_link_established_callback(self.link_came)
        self.say(**{"is": "ready", "v": VERSION, "address": self.here.hash.hex(),
                    "lib": "Reticulum " + check()["version"],
                    "limits": {"max": self.max,
                               "bits_per_second": BITS_SLOW if self.pace.slow else 0}}, **made)
        threading.Thread(target=self.announce, daemon=True).start()
        threading.Thread(target=self.tidy, daemon=True).start()

    def announce(self):
        """Say where we are: soon after the start, and now and then."""
        for wait in (2, 30, 120):
            time.sleep(wait)
            self.here.announce()
        while True:
            time.sleep(self.pace.announce)
            self.here.announce()

    # From others

    def link_came(self, link):
        with self.lock:
            self.incoming[link] = [time.monotonic(), []]
            extra = sorted(self.incoming, key=lambda k: self.incoming[k][0])[:-LINKS]
            for old in extra:
                del self.incoming[old]
        for old in extra:
            old.teardown()
        link.set_link_closed_callback(self.link_went)
        link.set_resource_callback(lambda resource: self.wanted(link, resource))
        link.set_resource_concluded_callback(lambda resource: self.arrived(link, resource))
        link.set_resource_strategy(self.rns.Link.ACCEPT_APP)

    def link_went(self, link):
        with self.lock:
            self.incoming.pop(link, None)

    def wanted(self, link, resource):
        """Whether to take a message. Ours are never compressed, and a
        compressed one could unpack to anything."""
        if resource.is_compressed() or not 0 < resource.get_data_size() <= self.max:
            return False
        now = time.monotonic()
        with self.lock:
            seen = self.incoming.get(link)
            if seen is None:
                return False
            seen[0] = now
            seen[1] = [t for t in seen[1] if now - t < self.pace.message]
            if len(seen[1]) >= 2:
                return False
            seen[1].append(now)
        return True

    def arrived(self, link, resource):
        with self.lock:
            seen = self.incoming.get(link)
            if seen is not None:
                seen[0] = time.monotonic()
                del seen[1][:1]
        if resource.status != self.rns.Resource.COMPLETE:
            return
        with resource.data as f:
            data = f.read(self.max + 1)
        if 0 < len(data) <= self.max:
            self.say(**{"is": "got", "data": base64.b64encode(data).decode()})

    def tidy(self):
        while True:
            time.sleep(60)
            now = time.monotonic()
            with self.lock:
                idle = [k for k, seen in self.incoming.items() if now - seen[0] > IDLE_IN]
                for link in idle:
                    del self.incoming[link]
            for link in idle:
                link.teardown()

    # To others

    def send(self, line):
        number = line.get("id")
        try:
            to = line.get("to")
            if not (isinstance(to, str) and re.fullmatch("[0-9a-f]{32}", to)):
                raise Failed("not an address")
            if to == self.here.hash.hex():
                raise Failed("that is this server's own address")
            try:
                data = base64.b64decode(line.get("data") or "", validate=True)
            except ValueError:
                raise Failed("not base64")
            if not 0 < len(data) <= self.max:
                raise Failed("empty or too large")
            with self.lock:
                peer = self.peers.get(to)
                if peer is None:
                    if len(self.peers) >= PEERS:
                        raise Failed("too many servers at once")
                    peer = self.peers[to] = queue.Queue(WAITING)
                    threading.Thread(target=self.write_to, args=(to, peer), daemon=True).start()
                try:
                    peer.put_nowait((number, data))
                except queue.Full:
                    raise Failed("too many messages wait for that server")
        except Failed as e:
            self.say(**{"is": "failed", "id": number, "why": str(e)})

    def write_to(self, to, waiting):
        """Everything that goes to one server, a message at a time."""
        way = None
        while True:
            try:
                number, data = waiting.get(timeout=IDLE_OUT)
            except queue.Empty:
                with self.lock:
                    if not waiting.empty():
                        continue
                    del self.peers[to]
                break
            why = None
            # A link whose other end has gone is only noticed by using it.
            for _ in range(2):
                fresh = way is None or not way.open
                try:
                    if fresh:
                        way = self.open(bytes.fromhex(to))
                    self.pass_on(way, data)
                    why = None
                    break
                except Failed as e:
                    why = str(e)
                except Exception as e:
                    why = "%s: %s" % (type(e).__name__, e)
                if way is not None:
                    way.close()
                    way = None
                # Over radio one lost packet is enough to lose the opening.
                if fresh and not self.pace.slow:
                    break
            if why is None:
                self.say(**{"is": "sent", "id": number})
            else:
                self.say(**{"is": "failed", "id": number, "why": why})
        if way is not None:
            way.close()

    def open(self, to):
        rns = self.rns
        if not rns.Transport.await_path(to, timeout=self.pace.path):
            raise Failed("no way to that server is known")
        identity = rns.Identity.recall(to)
        if identity is None:
            raise Failed("that server hasn't announced itself")
        there = rns.Destination(identity, rns.Destination.OUT, rns.Destination.SINGLE,
                                "blastfurnace", "mesh")
        if there.hash != to:
            raise Failed("that address isn't a Blastfurnace server's")
        way = Way(rns, there)
        way.changed.wait(self.pace.link)
        if not way.open:
            way.close()
            # The way known may be an old one. Ask for the next attempt.
            rns.Transport.request_path(to)
            raise Failed("that server doesn't answer")
        return way

    def pass_on(self, way, data):
        way.changed.clear()
        resource = self.rns.Resource(data, way.link, auto_compress=False,
                                     callback=lambda _: way.changed.set())
        if way.open and not way.changed.wait(self.pace.message):
            resource.cancel()
        if resource.status != self.rns.Resource.COMPLETE:
            raise Failed("the message didn't get through")


def places(options, name):
    """An option that lists places, `host:port`."""
    found = options.get(name) or []
    if not (isinstance(found, list) and len(found) <= 8 and all(isinstance(p, str) for p in found)):
        raise Failed("%s must be a list of at most 8 host:port" % name)
    return found


def config(connect, listen):
    """A Reticulum configuration of our own, for the nodes named."""
    lines = ["[reticulum]", "enable_transport = no", "share_instance = no",
             "panic_on_interface_error = no", "[interfaces]"]
    for kind, wanted in (("Client", connect), ("Server", listen)):
        for n, place in enumerate(wanted, 1):
            if not re.fullmatch(r"[A-Za-z0-9._:\[\]-]{1,253}:[0-9]{1,5}", place):
                raise Failed("not host:port: %r" % place)
            host, port = place.rsplit(":", 1)
            host = host.strip("[]")
            lines += ["[[%s %d]]" % (kind, n), "type = TCP%sInterface" % kind, "enabled = yes"]
            if kind == "Client":
                lines += ["target_host = " + host, "target_port = " + port]
            else:
                lines += ["listen_ip = " + host, "listen_port = " + port]
    return "\n".join(lines) + "\n"


def main():
    # Not from here: a file beside this one must not stand in for a library.
    here = os.path.dirname(os.path.abspath(__file__))
    sys.path[:] = [p for p in sys.path if p and os.path.abspath(p) != here]
    # Only our lines go to standard output, whatever a library prints.
    out = os.fdopen(os.dup(1), "w", encoding="ascii")
    os.dup2(2, 1)
    found = check()
    if "--check" in sys.argv[1:]:
        print(json.dumps(found), file=out, flush=True)
        return 0
    carrier = Carrier(out)
    if found["state"] != "ready":
        carrier.say(**{"is": "no", "state": found["state"], "why": found["why"]})
        return 1
    started = False
    for text in sys.stdin.buffer:
        try:
            line = json.loads(text)
            do = line.get("do")
        except (ValueError, AttributeError):
            continue
        if do == "start" and not started:
            try:
                if line.get("v") != VERSION:
                    raise Failed("this carrier speaks version %d of the interface" % VERSION)
                carrier.start(line)
            except Exception as e:
                why = str(e) if isinstance(e, Failed) else "%s: %s" % (type(e).__name__, e)
                carrier.say(**{"is": "no", "state": "failed", "why": why})
                return 1
            started = True
        elif do == "send" and started:
            carrier.send(line)
    # Reticulum tidies up as Python ends; don't wait for it for ever.
    end = threading.Timer(5, os._exit, (0,))
    end.daemon = True
    end.start()
    return 0


if __name__ == "__main__":
    sys.exit(main())
