# Roadmap

Blastfurnace has no release dates: each version ships when it is ready.
What's planned can change; follow the issues labelled `roadmap` for the
latest.

## 1.0: the protocol, the server and the CLI

1.0 is the first version whose protocol and HTTP API we promise to keep
compatible. Before it:

- The protocol specification as its own versioned document, with a
  conformance suite any client or server can run.
- Federation between servers, and end-to-end encrypted spaces (MLS).
- A Radicle forge adapter (Gitea, Forgejo, GitHub and GitLab are done,
  with write-back).
- Channel adapters (email, Matrix, Telegram, Discord, SMS and others) and
  connectors for project management tools.
- Importers from other team tools.
- An outside security review of the cryptography, federation and the
  gateways.

## 1.1: reference apps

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

## Ideas, not designed yet

- **Guilds.** A level above a team: a guild that people ("smiths") from
  many teams and servers can belong to. What a guild is for, who runs
  one and how it relates to spaces, communities and federation are all
  open.
