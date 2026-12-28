# Roadmap

Blastfurnace has no release dates: each version ships when it is ready.
What's planned can change; follow the issues labelled `roadmap` for the
latest.

## 1.0: the protocol, the server and the CLI (released)

1.0.0 came out on 23 December 2026, 1.0.1 on 24 December, 1.0.2 and
1.0.3 on 27 December, and 1.0.4, 1.0.5 and 1.0.6 on 28 December. 1.0 is the
first version whose protocol and HTTP API we promise to keep compatible.
It brought:

- The protocol specification as its own versioned document, with a
  conformance suite any client or server can run.
- Federation between servers, and end-to-end encrypted spaces (MLS).
- A Radicle forge adapter (Gitea, Forgejo, GitHub and GitLab are done,
  with write-back).
- Channel adapters (email, Matrix, Telegram, Discord, SMS and others) and
  connectors for project management tools.
- Importers from other team tools.
- An outside security review of the cryptography, federation and the
  gateways: under way, not finished at 1.0 (see docs/SECURITY.md).

## 1.1: reference apps, and what 1.0 left open

- End-to-end encrypted spaces out of preview, on OpenMLS 0.10 final, once
  the outside review has covered them.
- Security review items accepted for 1.0 (docs/security/REVIEW-2026-12-18.md):
  item 9, a timestamp in project mail webhook signatures (with the mail
  relay sending one), and item 12, limiting who may import Discord data
  packages, whose direct messages could be made up by the importer.
- Device trust: comparing log heads inside encrypted messages, and
  notices (new sign-in, a person's keys changed).

Small apps for macOS and iOS (SwiftUI), Windows, Linux and the web
(Tauri), and Android, that show every protocol function plainly, as a
starting point for anyone writing a client.

### A multi-platform dashboard viewer

An app for macOS, iOS, Windows, Linux and Android for people who look
after servers. The server's built-in dashboard (`/dashboard`, also shown in
Smithy) covers looking at one server; this covers the rest: several
servers at once, side by side, and their alerts as notifications while
the app is closed. It reads the same dashboard API
(`GET /v1/admin/dashboard`) and changes settings through the public admin
API, so it also shows how to build one.

### Several teams on one server

One Blastfurnace that hosts more than one team, each wholly apart: its own
data folder, database and encryption key, its own address, accounts,
admins and backups. A server admin makes a team with one step; updates and
monitoring happen once for all of them, and a team moves to a machine of
its own by moving its folder. Teams never share one database, so a mistake
can't show one team another team's data. Still open: whether one person
can use the same account in several teams or has one in each, and how
apps switch between teams. Until then, a second team runs as a second
server with its own folder and address.

## Ideas, not designed yet

- **Guilds.** A level above a team: a guild that people ("smiths") from
  many teams and servers can belong to. What a guild is for, who runs
  one and how it relates to spaces, communities and federation are all
  open.
