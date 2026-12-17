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
- Quick starts for macOS, Linux and Docker; API and MCP references.
- An outside security review of the cryptography, federation and the
  gateways.
- Dependency upkeep: move from chrono (unmaintained) to jiff, and to
  ed25519-dalek on curve25519-dalek 5. Both are listed as accepted
  advisories in `deny.toml` until then.

## 1.1: reference apps

Small apps for macOS and iOS (SwiftUI), Windows, Linux and the web
(Tauri), and Android, that show every protocol function plainly, as a
starting point for anyone writing a client.

### A server admin app

A separate demo app for whoever runs a server, built after Smithy 1.0:
the server's health (uptime, database and log size, listeners and
certificates, federation and DHT peers, agent runs, connectors such as
forges, Basecamp and MCP servers, recent audit entries) and every server
setting (name, registration and invites, the server's AI, the secret
firewall, log retention and escrow, signposts). It uses only the public
admin API, so it also shows how to build one.
