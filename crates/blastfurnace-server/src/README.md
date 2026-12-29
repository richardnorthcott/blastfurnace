# Server source (`src/`)

**One job:** the reference server's HTTP API, host-side event log and
every optional feature. Start with `lib.rs` (the router, `FEATURES`,
capabilities) and `main.rs` (the `blastfurnace-server` command). Each
file's `//!` comment says what it does; grep for the route or feature name
rather than reading big files whole.

Flat files, by area (folders have their own README):

- **Core:** `lib.rs`, `main.rs`, `db.rs` (accounts, tokens, invites,
  audit chain), `hidden.rs` (admins who hid their account), `errors.rs`, `perms.rs`, `roles.rs`, `guard.rs` (prompt
  firewall), `readstate.rs`, `search.rs`, `web.rs`, `tls.rs`,
  `tailscale.rs`, `bonjour.rs`, `outbound.rs` (requests to addresses
  people gave), `logs.rs`, `admin.rs`,
  `dashboard.rs` (its page is `web/dashboard.*`), `hosting.rs` (several
  teams on one server, each a process of its own).
- **Discovery and trust:** `dht.rs`, `signpost.rs`, `anchor.rs`,
  `e2ee.rs`; folders `federation/`, `hub/`, `mesh/`
  (carriers), `weld/`, `flux/`.
- **Forge and pull requests:** `forge.rs` (webhooks), `forge_write.rs`,
  `forge_prs.rs`, `forge_flow.rs`, `forge_stacks.rs`, `forge_queue.rs`,
  `forge_releases.rs`, `radicle.rs`, `changes.rs` (jj).
- **Agents and AI:** `floor.rs`, `commissions.rs`, `ai.rs`, `ai_lend.rs`,
  `machines.rs` (searches between a person's machines),
  `jobs.rs` (jobs a person writes to their own machines),
  `secrets.rs` (an agent's run asking a person for a secret),
  `mail_asks.rs` (emails asked of a person's own mail app),
  `t3code.rs`, `t3_groups.rs`,
  `skills.rs`, `isolation.rs` (the isolation setting and agents' floors),
  `tools.rs`, `mcp.rs` (remote MCP servers), `connect.rs`
  (the server as an MCP server).
- **Chat and community:** `chat.rs`, `scheduled.rs`, `unfurl.rs`,
  `community.rs`, `directory.rs`, `apps.rs`, `automod.rs`,
  `meetings.rs`, `calendar.rs`; folders `everyday/`, `voice/`.
- **Getting people in:** folder `onboarding/` (sign-in by email, invites,
  pairing, Git signup).
- **Work and workflows:** `workflow.rs`, `standing.rs`, `tools_down.rs`, `bellows.rs`,
  folder `daily_reports/` (what people did today, drafted from the record), `forms.rs`,
  `portfolios.rs`, `spend.rs`, `library.rs`, `files.rs` (folder
  `files/`: OneDrive and SharePoint),
  `attachments.rs`, `desk.rs` (The Counter); folder `desk/`.
- **Other tools:** `integrations.rs`, `basecamp.rs`, `mail.rs`; folders
  `mail/`, `sandboxes/`, `slack/`, `smelter/`, `teams/`, `tongs/`,
  `tuyeres/`. `bridge.rs` holds what `slack/` and `teams/` share.

**Read first:** `docs/ARCHITECTURE.md`, then the spec section or
[docs/protocol](../../../docs/protocol/README.md) section for the feature you touch.

**Don't load:** `desk.html`, `form.html`, `forms.html` (served pages).

**Tests:** unit tests in most files; end to end (real server, real
clients) in `crates/blastfurnace-client/src/tests*.rs` and
`crates/blastfurnace-client/tests/`; the conformance suite in
`crates/blastfurnace-conformance/tests/conformance.rs`.
