# Reticulum for Blastfurnace

`blastfurnace-reticulum.py` is a [carrier](../README.md): it takes a
Blastfurnace server's messages to other servers over a
[Reticulum](https://reticulum.network) network.

It uses the Reticulum that you install yourself, through its public API.
Nothing of Reticulum is in this folder or in Blastfurnace, and Reticulum has a
licence of its own, which you accept when you install it.

The carrier is a program of its own, under the [MIT licence](../LICENSE). It
takes only what the server has sealed already, and never relays other
people's traffic.

## What it needs

- Python 3.8 or later.
- Reticulum 1.6.1 or later, but before 2.0: `pip install rns`, or
  `pipx install rns`. Older versions make no proof-of-work stamps, and nodes
  that run 1.6.2 drop traffic without them.

`python3 blastfurnace-reticulum.py --check` says what is installed. Setup is
in [docs/RUNNING.md](../../../docs/RUNNING.md), "When the internet is down".

## Options

| Option | |
|---|---|
| `connect` | Reticulum nodes to connect to over TCP, a list of `host:port` |
| `listen` | addresses to take TCP connections at, a list of `ip:port` |
| `slow` | `true` when the way goes over radio such as LoRa: messages of at most 32 KiB, longer waits, few questions |

With `connect` or `listen`, a Reticulum runs for this server alone. With
neither, the Reticulum already running on the computer (`rnsd`) is used, with
all its interfaces.

## On the network

The destination is `blastfurnace.mesh`, a single destination, announced after
the start and now and then; its hash, 32 hex digits, is the address. Each side
opens its own `Link` to the other, and each message is one `Resource` on it,
not compressed. The other side takes no compressed resource and none over
`max`. The server keeps the private key of the identity, so the address stays.

A new address takes Reticulum seconds to several minutes of proof of work, once.
Until then others can't find it.

## What it was tested with

On 2026-12-27, on Linux: Reticulum 1.6.1 and 1.6.2, connected directly, and
1.6.2 through nodes that ran 1.1.2, 1.5.4, 1.6.1 and 1.6.2. A node that ran
0.9.4 didn't carry the links. Between two Macs (macOS 27.3, Apple's Python 3.9
and Python 3.15) with Reticulum 1.6.2, over a VPN. Not yet tested: Windows, a
real radio.

## Tests

```sh
python3 test_carrier.py
```

Run them with a Python that has Reticulum. Without it, the tests that need it
are skipped.
