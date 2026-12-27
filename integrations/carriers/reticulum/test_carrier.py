# SPDX-FileCopyrightText: 2026 Enfour, Inc.
# SPDX-License-Identifier: MIT
"""Two of the carrier talking to each other over the installed Reticulum.

    python3 test_carrier.py

Run it with a Python that has Reticulum; without it only the check is tested.
It takes a minute or two, most of it Reticulum's proof of work.
"""

import base64
import importlib.util
import json
import os
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

sys.dont_write_bytecode = True

PROGRAM = os.path.join(os.path.dirname(os.path.abspath(__file__)), "blastfurnace-reticulum.py")
spec = importlib.util.spec_from_file_location("carrier", PROGRAM)
carrier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(carrier)


class Running:
    def __init__(self, home, **start):
        self.p = subprocess.Popen([sys.executable, PROGRAM], text=True, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.lines = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        keep, v = start.pop("keep", ""), start.pop("v", 1)
        self.say(do="start", v=v, dir=home, keep=keep, options=start, max=1 << 20)
        self.first = self.next(60)

    def read(self):
        for line in self.p.stdout:
            self.lines.put(json.loads(line))

    def say(self, **line):
        self.p.stdin.write(json.dumps(line) + "\n")
        self.p.stdin.flush()

    def send(self, number, to, data):
        self.say(do="send", id=number, to=to, data=base64.b64encode(data).decode())

    def next(self, seconds):
        return self.lines.get(timeout=seconds)

    def stop(self):
        self.p.kill()
        self.p.wait()
        self.p.stdin.close()
        self.p.stdout.close()


class Check(unittest.TestCase):
    def test_versions(self):
        from importlib import metadata
        real = metadata.version
        self.addCleanup(setattr, metadata, "version", real)
        for version, state in (("1.6.0", "old"), ("0.9.4", "old"), ("1.6.1", "ready"),
                               ("1.6.10rc1", "ready"), ("1.12.0", "ready"), ("2.0.0", "new"),
                               ("odd", "old")):
            metadata.version = lambda _, v=version: v
            found = carrier.check()
            self.assertEqual(found["state"], state, version)

    def test_configuration(self):
        text = carrier.config(["rns.example.com:4965", "[::1]:4242"], ["0.0.0.0:4242"])
        self.assertIn("target_host = ::1\ntarget_port = 4242\n", text)
        self.assertIn("listen_ip = 0.0.0.0\n", text)
        for bad in ("x", "a b:1", "x:1\n[[more]]", "x:1\n", "x = y:1", "#:1"):
            with self.assertRaises(carrier.Failed, msg=bad):
                carrier.config([bad], [])


@unittest.skipUnless(carrier.check()["state"] == "ready", "Reticulum isn't installed for this Python")
class Two(unittest.TestCase):
    def test_messages(self):
        home = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, home, ignore_errors=True)
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            at = "127.0.0.1:%d" % s.getsockname()[1]
        a = Running(home + "/a", listen=[at])
        self.addCleanup(a.stop)
        b = Running(home + "/b", connect=[at])
        self.assertEqual((a.first["is"], b.first["is"]), ("ready", "ready"))
        secret, to_a, to_b = b.first["keep"], a.first["address"], b.first["address"]
        self.assertEqual((len(secret), len(to_b)), (128, 32))
        self.assertEqual(a.first["limits"], {"max": 1 << 20, "bits_per_second": 0})

        # The first may be too early: a new address takes a proof of work.
        until = time.monotonic() + 240
        for one, other, to in ((a, b, to_b), (b, a, to_a)):
            while True:
                self.assertLess(time.monotonic(), until)
                one.send(1, to, b"hello")
                if one.next(120)["is"] == "sent":
                    break
            self.assertEqual(other.next(5)["data"], base64.b64encode(b"hello").decode())

        for number, size in enumerate((1, 6000, 1 << 20), 2):
            data = os.urandom(size)
            a.send(number, to_b, data)
            self.assertEqual(base64.b64decode(b.next(60)["data"]), data)
            self.assertEqual(a.next(60), {"is": "sent", "id": number})

        # What can't be sent is answered, and does no harm.
        a.say(do="what")
        a.p.stdin.write("[]\nnot json\n")
        for number, to, data in ((10, to_b, ""), (11, to_a, "eA=="), (12, "../..", "eA=="),
                                 (13, None, "eA=="), (14, to_b, "%")):
            a.say(do="send", id=number, to=to, data=data)
            line = a.next(5)
            self.assertEqual((line["is"], line["id"]), ("failed", number))

        # The other end is killed, and comes back with the same address.
        b.stop()
        b = Running(home + "/b", connect=[at], keep=secret)
        self.addCleanup(b.stop)
        self.assertEqual(b.first["address"], to_b)
        self.assertNotIn("keep", b.first)
        until = time.monotonic() + 120
        while True:
            self.assertLess(time.monotonic(), until)
            a.send(20, to_b, b"again")
            if a.next(120)["is"] == "sent":
                break
        self.assertEqual(b.next(5)["data"], base64.b64encode(b"again").decode())

        # It ends when its input does.
        a.p.stdin.close()
        self.assertEqual(a.p.wait(15), 0)

    def test_what_cannot_start(self):
        home = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, home, ignore_errors=True)
        for start in ({"v": 9, "listen": ["127.0.0.1:1"]}, {"connect": ["x:1\n[[more]]"]},
                      {"connect": "x:1"}, {"listen": [1]}):
            r = Running(home, **start)
            self.addCleanup(r.stop)
            self.assertEqual(r.first["is"], "no")


if __name__ == "__main__":
    unittest.main()
