# Changelog

All notable changes are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) as described in
[docs/RELEASING.md](docs/RELEASING.md).

## [Unreleased]

### Added

- First open-source tree: the protocol (`blastfurnace-proto`), engine
  (`blastfurnace-engine`), search (`blastfurnace-search`), client core
  (`blastfurnace-client`), C interface (`blastfurnace-ffi`), command line client
  (`blastfurnace-cli`) and reference server (`blastfurnace-server`).
- Posts, threaded comments, branching and bumping; spaces and roles;
  tasks, boards and the calendar; agent runs and nodes; workflows; the
  Library, memory and file-store cards; the Counter and the Forecourt;
  the Bellows and reminders; Spend; PLE1 encrypted logs; the second lock;
  anchoring; DHT discovery and the BEP 44 signpost (off by default).
- Forge webhooks for Gitea, Forgejo and GitHub.
- Post-quantum protection: hybrid Ed25519 + ML-DSA-65 signatures on every
  event, and TLS 1.3 preferring X25519MLKEM768.
