# Carriers

A carrier takes a Blastfurnace server's messages to other servers over some
network other than the internet: radio, a satellite service, a serial line, a
folder on a shared drive. The server uses one when it can't reach another
company's server the usual way, for shared spaces
([spec §18](../../docs/spec/blastfurnace-protocol-1.0.md#18-federation-over-other-networks)).

| Folder | |
|---|---|
| [reticulum](reticulum/README.md) | uses the [Reticulum](https://reticulum.network) you installed |
| [example](example/example.py) | through a folder; about 150 lines, to copy |

Each is a program of its own, in any language, that talks to the server in
lines of JSON. Those here are under the [MIT licence](LICENSE); one you write
can have any licence.

A carrier only ever gets messages that the server has sealed with
post-quantum keys. It sees how large they are and where they go, and nothing
of what is in them, who wrote them or which space they belong to. So it needs
no encryption of its own, and can use a network that anyone listens to.

## Installing one

A carrier is a folder named after it, with a `carrier.json` in it. The server
looks for it in:

1. the folders in `BLASTFURNACE_CARRIERS`, if that is set (full paths,
   separated like `PATH`), and nowhere else then;
2. `carriers/` beside `blastfurnace-server`;
3. `../share/blastfurnace/carriers/` from there.

Nothing in the server's settings can name a program to run. An installed
carrier is off until a server admin turns it on:

```bash
blastfurnace carriers
blastfurnace carrier_settings carrier=example enabled=true options='{"folder": "/mnt/shared"}'
```

Several can be on at once. The server takes free ones before those that cost
money, then the one with the shorter delay, then the faster, and tries the
next when one fails.

## carrier.json

```json
{
  "carrier": "example",
  "title": "Example",
  "about": "What it is, and its options.",
  "interface": 1,
  "run": "example.py",
  "python": { "beside": [] },
  "secret_options": []
}
```

| Field | |
|---|---|
| `carrier` | its name, the same as the folder's: 1 to 32 of `a-z`, `0-9` and `-`, not at either end. It is also the network's name: servers whose carriers have the same name try to reach each other over it, so choose one that nobody else uses for something different |
| `title`, `about` | for people |
| `interface` | the version of the interface below: `1` |
| `run` | the program, a file in the same folder |
| `python` | optional: `run` is a Python script. The server finds a Python 3 and asks the script, with `--check`, whether it has what it needs there. `beside` names commands that come with what it needs: the Pythons they run with are asked first, so an installation by `pipx` is found |
| `secret_options` | optional: options that are never shown again once set |

## Interface, version 1

One JSON object a line, in UTF-8. The server writes to the program's standard
input and reads its standard output. The first line in is `start`; the first
line out, within 60 seconds, is `ready` or `no`. The program ends after `no`,
and when its input ends. What it writes to standard error goes to the server's
log. Both sides ignore fields and lines they don't know, so that version 1 can
grow; a change that would break a carrier gets a new version.

To the carrier:

| Line | Meaning |
|---|---|
| `{"do":"start","v":1,"keep":"…","dir":PATH,"options":{…},"max":1048576}` | `keep`: what the carrier last asked to have kept, or empty. `dir`: a folder for files of its own; it may not exist yet. `options`: what the admin set, unchecked. `max`: the largest message the server sends or takes, in bytes |
| `{"do":"send","id":1,"to":ADDRESS,"data":BASE64}` | Send a message to an address on this network. `id` is the server's |

From the carrier:

| Line | Meaning |
|---|---|
| `{"is":"ready","v":1,"address":ADDRESS,"lib":"…","keep":"…","limits":{…}}` | Running. `address`: where other servers reach this one; 1 to 256 visible ASCII characters that mean something to the same carrier elsewhere. Not needed when it only sends. `lib`: what it uses, for people |
| `{"is":"no","why":"…"}` | It can't start; `why` is shown to the admin |
| `{"is":"got","data":BASE64}` | A message arrived. Who sent it needn't be known: the sealed message says |
| `{"is":"sent","id":1}` | The other side has all of message `id`; or, on a network that can't tell, it was handed over |
| `{"is":"failed","id":1,"why":"…"}` | Message `id` didn't get there, as far as is known |
| `{"is":"limits","limits":{…}}` | The limits changed, for example when a satellite link became slower. `direction` can't change between receiving and not while it runs |
| `{"is":"keep","keep":"…"}` | Keep this text for the next start, at most 16 KiB. The server stores it in its encrypted database: the place for a key. It can also come with `ready` |

Every `send` is answered once, by `sent` or `failed`; the server gives up
waiting after some minutes. A message may arrive more than once, late, out of
order, or after `failed`: the server sorts that out. A message that arrives
must be whole.

### Limits

What the carrier says of its network. All are optional.

| Field | Without it | |
|---|---|---|
| `max` | the server's | the largest message in bytes, at least 8192. Networks with small packets need the carrier to split messages and put them together again |
| `bits_per_second` | `0`: fast, or not known | its usual speed |
| `delay_seconds` | `0` | how long a small message usually takes to arrive, at most 600 |
| `cost` | `free` | `paid`: use costs money |
| `direction` | `both` | `send`: this end can only send. `receive`: this end can only receive |

The server sends less at a time, waits longer and asks for news only every
half hour when the network is `paid`, slower than 20,000 bit/s, or takes 5
seconds or more. A short post is about 6 KB, because post-quantum signatures
are large; the first contact of a day adds about 10 KB.

A server that sends over a one-way network must receive its answers another
way: two carriers, one for each direction, make a pair. With a delay of more
than about 20 seconds, set the shared space up while the servers can reach
each other some other way, since inviting and accepting wait for an answer.

### --check

Run with `--check`, the program writes one line and ends within 10 seconds,
without starting anything:

```json
{"is":"check","state":"old","version":"1.5.4","why":"Example 2 or later is needed"}
```

`state` is `ready`, `missing`, `old` or `new` (than it works with), of
whatever the carrier needs. `version` may be `null`.

## Writing one

- Treat `to` as a stranger wrote it: it comes from other servers' cards.
  Treat `options` as an admin typed it.
- Never write anything but these lines to standard output.
- Don't pass on more than `max`, and don't trust what arrives to keep to it.
- The program gets little of the server's environment (`HOME` and the like).
- The [example](example/example.py) takes `limits` as an option, so you can see
  how a server behaves over a network like yours before you have it.
