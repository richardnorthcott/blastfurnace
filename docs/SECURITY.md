# Security

Report vulnerabilities privately to Enfour, Inc. rather than in an issue.

**Review status at 1.0.** The code has had an internal review
([security/REVIEW-2026-12-18.md](security/REVIEW-2026-12-18.md)). An
outside security review of the cryptography, federation and the gateways
is in progress and not finished. End-to-end encrypted spaces are a
preview in 1.0 (they use OpenMLS 0.10, still a release candidate). Two
low findings are accepted for 1.0 and planned for 1.1: project mail
webhook signatures carry no timestamp (item 9), and whoever imports a
Discord data package could make up its direct messages (item 12).

What is guaranteed, and which test proves it, is in
[GUARANTEES.md](GUARANTEES.md).

## Identity and signatures

- Each device has its own key pair: **Ed25519 and ML-DSA-65** (FIPS 204)
  together. An event is valid only if *both* signatures verify, so it
  stays safe if either algorithm falls, including to a future quantum
  computer.
- Signatures cover the canonical JSON of the event (sorted keys, no
  whitespace) with a domain-separation context (`blastfurnace-event-v1`). The
  event id is the SHA-256 of the same bytes, so ids can't be reused for
  different content.
- The device id is derived from its public keys. The **safety number**
  (Settings ▸ Security) is a fingerprint of them that people can compare
  in person.
- When a post or comment is deleted, the server erases its words and
  card from the log as well (redaction). A redacted entry can't carry a
  valid signature any more, so it comes with the signed delete that
  redacted it: a replica checks that delete, that it names the item, that
  the entry has no words left, and, when the delete reaches it in order,
  that its author could delete the item. The server can't pass off an
  unsigned event as a redacted one; it could still alter the structure
  (parent, kind) of a deleted item for a replica that never saw it.
- An event made by a newer version, which an app can't read yet, is
  kept unapplied only when its author's device signed it as sent; the app
  counts it and says so ("N items need a newer version"). The server
  can't hide an event by mangling it: one of a known kind that doesn't
  verify is refused (a security warning), and one renamed to an unknown
  kind is kept, flagged as unchecked and counted as a security warning.
  It can still withhold an event altogether, as it always could. Kept
  entries stay in the encrypted library; a delete of what they are about
  takes their words at once.
- Cards (structured content with buttons) can be posted by any writer, so
  their buttons may only run a short list of actions that act on the
  card's own post (react, resolve, comment on or close the linked issue,
  and the like), only when pressed, and the app asks before one that
  changes something outside.
- Device private keys are stored only inside the encrypted library and
  are zeroized in memory when dropped. Revoking a device (Settings ▸
  Security) ends its sign-in and the server stops accepting its events.

## Hidden servers

A server with the setting `hidden` on (feature `server.hidden`; off by
default) isn't announced or listed:

- it takes its record and its own entry back from the discovery table,
  answers no other node there, and publishes no signpost. Nodes that can't be
  reached at that moment drop the record within a day of its signing;
- it isn't announced with Bonjour, listed at the hub, or announced on Nostr
  relays (an earlier announcement gets a deletion request, which a relay may
  ignore; one made with a Flux key replaced since stays);
- `/v1/public/communities`, `/v1/public/apps` and `/v1/public/directory` are
  empty for anyone who isn't signed in, `/v1/public/teams` leaves it out, and
  every answer carries `X-Robots-Tag: noindex`.

This is about being found, not about getting in: accounts, invites and
permissions are what keep people out. It can't hide:

- **the server from someone who has its address**, or who tries every address
  and port on the internet. They reach the sign-in, and can read the server's
  name and address there. Only a private network such as Tailscale, or a
  firewall, prevents that;
- **its name in certificate logs.** Public authorities (Let's Encrypt, also
  for Tailscale) publish every certificate with its names, for good. A
  wildcard certificate or one from your own authority avoids it;
- **its DNS name** from whoever can read or guess it;
- **what others already know**: linked servers, the hub whose services you
  use, relays, other networks' carriers (a Reticulum helper announces its
  destination there, without the server's name or address), and copies made
  while it was listed.

## At rest

- The server's database and every client library are **SQLCipher**
  (AES-256) with a random 256-bit key. The engine refuses to open an
  unencrypted database.
- The server's key can be kept in the macOS Keychain, a systemd
  credential, a Docker secret or another file, wrapped by a cloud key
  service, or in `BLASTFURNACE_DB_KEY`
  ([RUNNING.md](RUNNING.md#the-database-key)). The default for trying it out
  is `<data>/db.key`, and the dashboard warns while the key is in the same
  folder as the database, since any backup of that folder holds both. The
  server can't see what a backup program copies, so it can't warn about a
  key elsewhere on the same destination. A key file others can read is
  refused. Without the key the data can't be read.
- `blastfurnace-server backup` writes backups under a key of their own,
  which it won't put in the backup's folder or, unless told to, on its
  disk. `backup verify` checks the files, every event's signature and the
  audit log's chain on a copy.
- Apps keep the library key in the platform's secure store (on Apple
  platforms a Keychain item, this device only, not synchronised).
- `secure_delete` is on, so deleted pages are overwritten.
- Signing out can erase the library from the device.

## In transit

- The server speaks **TLS 1.3 only** (rustls with aws-lc-rs) and
  prefers the hybrid **X25519MLKEM768** key exchange. `--pq-only`
  refuses clients that don't offer it.
- Plain HTTP is refused on anything but loopback unless
  `--insecure-http` is given (for use behind a TLS proxy only).
- The client refuses `http://` servers other than loopback, prefers
  post-quantum key exchange and checks certificates with the platform
  verifier (so the Mac's trust settings apply).

## Accounts

- Passwords: at least 10 characters, hashed with **Argon2id** (19 MiB,
  2 passes). Failed sign-ins take the same time whether or not the
  account exists.
- Sessions: random bearer tokens, stored only as SHA-256. Each ends when
  idle and at an absolute limit from when it was made, by type (below).
  Changing a password signs out every device.
- Registration: nobody becomes admin by registering first (see "First
  administrator"). After setup, only by invite, or by an address or Git
  account the admin's rules let in (next section; none until an admin sets
  them), unless an admin sets "New accounts" to "Anyone" (or the server
  runs with `--open-registration`). Then anyone who reaches the server gets
  an ordinary account: they see who is here and can read and join every
  open workspace, so make those for your team only "closed" first. Attempts
  are limited per network.

### First administrator

Threat: whoever reaches a fresh server first would own it. A new server
has no admin and **waits for setup**:

- It listens on loopback only. Tailscale, `--https-listen`, Bonjour and a
  non-loopback `--listen` stay off, whatever is configured, and the log
  says why and how to finish. Once an admin exists they start, without a
  restart (the server notices a CLI-made admin within seconds).
- Every registration is refused (403, `code: "setup_required"`), from
  loopback too, except one carrying the **setup token**. The capability
  document says `"setup": {"needed": true, …}`.
- Two ways to finish, both needing the server's machine:
  `blastfurnace-server admin create` (the data folder and its key), or the
  setup token: 32 random bytes (`bfsetup_…`), made at each start without an
  admin, printed to the server's console (not the in-memory log the
  dashboard shows) and written to `<data>/setup-token` with mode 0600. Only
  its SHA-256 is stored; it is compared in constant time, lasts 24 hours,
  and is spent by a conditional delete inside the registration's
  transaction, so of two racing uses exactly one makes an account. A
  restart or `blastfurnace-server setup-token` makes a new one; making an
  admin deletes the token and its file.
- Not chosen: "first request from loopback wins". A reverse proxy, an SSH
  tunnel or another user on the same machine all arrive from loopback.
- Docker: loopback inside the container isn't published, so finish with
  `docker compose exec … blastfurnace-server admin create` or with the
  token from `docker compose logs`.

### Session lifetimes

The server decides a session's type from how it was made, never from what
the client says: an agent account's sign-in is **agent**; a sign-in or
registration whose request carries browser headers (`Origin`,
`Sec-Fetch-Site`/`Sec-Fetch-Mode`) is **web**; others are **app**; sessions
the server makes for its own connectors, integrations and apps are
**internal**. A native app can't pass as web to get longer (web is the
shorter), and a page can't drop the browser's headers.

| Type | Idle | Absolute | Setting (bounds) |
| --- | --- | --- | --- |
| web | 12 h | 7 days | `session_web_idle_hours` (1–72), `session_web_days` (1–30) |
| app | 30 days | 90 days | `session_app_idle_days` (1–90), `session_app_days` (1–365) |
| dashboard | 15 min | 8 h | `session_dashboard_idle_minutes` (5–120), `session_dashboard_hours` (1–24) |
| MCP access token | 1 h | 1 h | fixed; its refresh token follows the app limits |
| agent (worker sign-in) | none | automation lifetime | below |

Admins change them in Settings ▸ Sessions (`PUT /v1/admin/settings`);
values outside the bounds are clamped, idle never exceeds absolute. An
ended session answers 401 `signed_out`, as before. `GET /v1/session`
shows a session's type, limits and freshness.

Migration: sessions made before this change get a type from how they were
made (the server's own: internal; an agent account's: agent; everything
else: web, the shortest) and end at their creation time plus that type's
absolute limit: they don't get a new lifetime.

### Automation credentials

Admin keys (`bfadm_`), integration tokens (`bfit_`), bot app tokens
(`bfapp_`) and agent (worker/node) sessions all end. Default lifetime 90
days (`automation_days`, 1–365), never more than `automation_max_days`
(default 180, at most 365), even when one asks for longer. Within a
quarter of its lifetime (at most 14 days) before the end, it is listed
with `expires_soon: true` and `rotate_by`, and the dashboard's health
check lists it. Rotating (`POST /v1/admin/keys/{id}/rotate`,
`/v1/integrations/{id}/rotate`, `/v1/integration/rotate` with the token
itself, `/v1/apps/{id}/rotate`, `/v1/session/rotate` for an agent's
session) gives a new secret with a full lifetime; the old one keeps
working for `automation_overlap_minutes` (default 60, 1–1440; 5 minutes
for agent sessions), so running automation can switch without a gap.
A replaced secret can't rotate again. Rotating twice ends the first
overlap: do that, or revoke, when a secret leaked. Agents aren't offered
making or rotating credentials over MCP. Connector (MCP) tokens: access 1 h,
refresh within the app limits. Old credentials made before this change
end 90 days after they were made.

### Fresh authentication

Some admin changes need the password typed within the last
`reauth_minutes` (default 10, 1–60). Signing in or registering counts;
otherwise `POST /v1/session/reauth {password, code?}` (rate limited like
sign-in, audited). With a second factor on (`signin.mfa`: an
authenticator app, with ten single-use recovery codes for a lost phone),
the code is needed there too, as at sign-in, so a stolen password alone
neither signs in nor confirms admin work. `admin_mfa: required` keeps
admins without one from sensitive changes until they turn it on.
Passkeys and security keys (`signin.passkey`, WebAuthn bound to the
server's own address, so phishing pages get nothing) count as that
second factor too. Without it the answer is 403
`{"error": "reauth_required: …", "code": "reauth_required"}`.
They are: making or rotating admin keys; changing admins (`/v1/admin/maesters`)
and server settings, sign-up, directory, firewall, anchor, AI, mail and
channel settings; federation (settings, accepting requests, links, blocks,
key rotation); hub settings and publishing; carrier settings and cards; Weld requests and gateway;
connecting, changing or disconnecting a sandbox provider, the isolation setting and the
server's floor for agents' policies; downloading log segments; exporting a whole space or community
(`scope` other than `mine`). Admin keys are exempt (a supervisor has no
password; a key can't make keys, change how long sessions, keys and
tokens last, or touch isolation, agents' policies or sandbox providers at
all, and it expires); the server's own
sessions (connectors, integrations) are never fresh, so an AI connector
can't do any of these.
- Sign-in is rate limited to 20 attempts per address per 5 minutes;
  changing a password counts too, since it checks the old one. Every
  limit answers 429 with `Retry-After`.
- Every account and security change goes into an **audit log** whose
  entries are hash-chained; `blastfurnace-server audit-verify` checks the chain.

## Getting in: email, invites, pairing and Git

[protocol/onboarding.md](protocol/onboarding.md) has the flows. What they
hold to:

- **A mailbox is not a key to an account.** A mailed code gives a ticket
  that proves the address. It can make a new account where the admin's rule
  or an invite allows one. For an existing account it only says which
  handle to sign in as: the password is still needed, as before, or pairing
  with a device already signed in. There is no reset by mail. So taking
  over a mailbox opens no account, no history and no encrypted space. The
  price: someone with neither password nor device asks a server admin.
- **An address is linked only by the account's owner**, never matched to an
  existing account by itself. Linked addresses are shown to that person and
  to server admins, and aren't in the directory.
- **Asking for a code tells a stranger nothing.** The server doesn't look
  for an account at that point and mails after it has answered, so answer,
  status and timing don't depend on it. Limits count every address alike.
- **Codes, tickets, invite links and pairing codes** are random, kept
  hashed (codes as an HMAC), short-lived, used once and limited in tries.
  A code is tied to the app that asked for it, so a stranger can't burn it.
  Mail is limited per address (whoever asks), per network and for the whole
  server, and not sent to addresses that bounced, complained or opted out.
- **Invites give nothing the sender couldn't**: rights are checked when
  sending and again when used, and the role is at most member. The sender
  never learns whether an address has an account. An invite link is a
  bearer secret, so using it doesn't prove the address it went to.
- **Pairing trusts the two devices, not the server.** Both compute the
  number from both keys and two nonces, one committed to beforehand; the
  approval is signed by the old device and checked by the new one. A
  server that swaps a key shows different numbers. What this can't stop: a
  server could always list a device of its own in the directory. Others
  would see it there, and it still couldn't sign as your devices. Members'
  apps let a listed device into encrypted spaces, so compare fingerprints
  until devices approve each other.
- **Git tokens** go only to hosts the admin listed, through the same
  checked connection as other outbound requests (address pinned, no
  redirects), are used for a few reads and dropped: not stored, logged or
  echoed. Accounts are matched by the forge's user number, not the name. A
  listed host is trusted to say who is in an organization.
- **`.blastfurnace.json`** is untrusted: https only, 16 KiB, no redirects,
  public addresses only, always shown as unverified, never joined.
- **No agents.** Agent accounts, connectors, integration tokens and admin
  keys are refused, by the server as well as by the MCP tool list.

## Admin keys

An admin key (`bfadm_…`) is for a supervisor on the server's machine. It
ends after the automation lifetime and is rotated in place (above). It
is stored hashed, reaches `/v1/admin/` only (anything else answers 403),
acts as the admin who made it, can't make another key, and stops working
when revoked or when that person is no longer an admin. The program that
writes anchors to a chain runs on the server's machine, so it is only set
there: `PUT /v1/admin/anchor` keeps the existing command.

## Accounts limited to areas

A server admin can limit a member to some areas (calendar, support,
community); direct messages always work ([admin.md](protocol/admin.md),
`access.areas`). The limit is kept in the server's database and checked in
the server, not in the app:

- **Closed by default.** Every HTTP route is listed as open to an area or as
  closed, a route in neither list is refused to a limited account, and a test
  fails until it is listed. Signed events are checked by kind in the same way.
  Tokens, MCP connections and exports that act for the account meet the same
  check, because they reach the server by the same routes.
- **Nobody is left half limited.** Someone still in a space outside their
  areas is taken out of it in the same step, or nothing changes. Open streams
  and calls in closed areas end at once.
- **Giving access back needs a person.** An admin key can take access away or
  narrow it. Widening it needs an admin signed in with a fresh password. A
  limited account can't be made a server admin.

What it doesn't do: a limited member still sees the names of everyone on the
server, and every post of a space they are in, so a support desk needs a space
of its own. A device that is offline keeps what it had until it connects
again, and a modified client could keep it for good. Where registration is
open, a limited person can make a second account without a limit.

## The dashboard (`/dashboard`)

- **Who sees it.** The page itself is the same on every server and says
  nothing about this one. The numbers come from `GET /v1/admin/dashboard`,
  which checks the caller is a server admin on every request. Admin actions
  on the page use the ordinary admin routes with the admin's own session;
  the page has no rights of its own.
- **What's in it.** No secrets, message text, customers' data or audit
  details. Stored errors can quote a private address or a reply, so only a
  code and fixed words come out. Names of connectors, partner domains,
  admins' and members' handles in the latest audit entries, and the
  server's addresses are in it.
- **XSS.** Names in the document are written by members and other servers.
  The page only ever sets text, the policy allows no inline script or style
  and no other origin, and Trusted Types with no policy make the browser
  refuse HTML from strings. Alert links are followed only to the page's own
  sections.
- **CSRF and clickjacking.** There are no cookies: each request carries a
  bearer token another site can't add. The page can't be framed
  (`frame-ancestors 'none'`, `X-Frame-Options: DENY`), and each admin
  action asks first.
- **Links for apps.** A link's code is 256 random bits, kept hashed in
  memory, used once within a minute, and in the URL's fragment, so it isn't
  in access logs or a `Referer`; the page removes it from the address. It
  gives a read-only session: a `bfdash_` token reads the dashboard document
  and every other route refuses it. It lasts 8 hours at most, 15 minutes idle, and ends with
  the admin's role, with the session it was made from, or with the page
  being turned off. Making and opening a link are in the audit log. Whoever
  gets an unused link within its minute sees the dashboard, so apps open it
  at once and never show or store it. Agents and admin keys can't make one.
- **What's left.** The token of a link's session is in the tab's
  `sessionStorage`, readable by the program showing the page. A stolen
  admin session can do what that admin can, here as anywhere. Put
  `/dashboard` and `/v1/admin/` behind your own network when the server is
  public ([Running](RUNNING.md#the-dashboard)).

## Several teams on one server

A team beside the first (`hosting.rs`) is a process of its own with its own
database and key. No code path in one process can read another's data, and
sessions, invites, admin keys, rate limits and caches aren't shared. The
main server gets one line of numbers from each (name, address, health,
people, sizes, memory), never opens its database, and hands its admins
nothing people wrote.

- **What a team's process gets:** a cleaned environment (none of the main
  server's keys or settings) and its own folder (mode 0700). Its first
  admin's token is only in that folder and in the answer to the admin who
  made the team; it isn't logged.
- **What a team's admins can't do:** change where the team listens or its
  address, allow private hosts, turn on carriers, read the Keychain, or
  point the server's AI, project tools or channels at an address in the
  host's own network. The address is checked when it is saved and again
  when its name is looked up, also after redirects. Commands (anchoring)
  were never settable over HTTP.
- **One HTTPS port:** the main server reads the name from the TLS hello and
  passes the bytes on, unopened, to the team's loopback port, after a line
  that says who is connecting (PROXY protocol). The team holds its own
  certificate. A request for another team's name on an open connection
  gets 421, so a browser that shares connections under one certificate
  can't mix teams up. The name of a paused team leads nowhere, never to
  the main team.
- **Another program on the machine** can connect to a team's loopback port
  and claim any client address there, which weakens limits by address; it
  could do as much to a server behind a proxy.
- **What this doesn't stop:** all teams run as one system account. A hole
  that runs code in one team's process, or whoever owns the machine, reaches
  every team's files. Use separate accounts or machines where that matters.
- **Who learns of a team:** its name and address are public only while it
  is listed (`GET /v1/public/teams`); a new one isn't, on a server with an
  internet address, unless its maker says so.

## Connectors (`/mcp`)

Claude, ChatGPT and other MCP clients sign in with OAuth 2.1: dynamic
registration (https redirect URIs, or localhost), the person's handle and
password on the server's own page (no framing, no-store, rate limited,
failures audited), and PKCE S256. Codes work once and last 5 minutes;
access tokens last an hour, and refresh tokens turn over on every use
within the app limits above; all are stored hashed.

Each connector becomes a device of the account with its own Ed25519 key,
kept in a per-connector library encrypted with a random key that lives in
the server's encrypted database. It acts only through the MCP tools, so
the person's permissions and the prompt firewall apply.

**Capabilities.** Every client action declares what it can do, and each
capability has one default for MCP: scoped (reading, posting), an explicit
grant (tasks, source code, agents, other tools, managing a space) or
denied (local files, commands, credentials, administrators, accounts, a
person's own decisions). An action that declares nothing doesn't compile,
so a new one can't be offered by oversight. The person ticks grants on the
sign-in page and can take them back; an agent or a connector can't change
them. Every call is checked, not only the tool list,
and covers the action behind a card's button. See the
[MCP reference](reference/mcp.md#permissions). Signed in for one
workspace, it is offered only tools that name a space, post, run or
comment, and anything in another workspace is refused. Signing the device
out ends its tokens at once. The server does hold that device key: a
connector's posts are signed by the server on the person's behalf, which
the device's name makes plain.

A connector runs inside the server, so nothing it is sent may name a path
on the server's machine. Its client is marked as server-side, and the
client's dispatch refuses, with a `forbidden` error, every action that
works on local files (`skills_sync`, `skill_pull`, `tool_install`,
`memory_folder`, `jj_changes`, `jj_publish`, the device log actions,
`agent_transcript_read`, `agent_transcripts`, `code_workspace_read`, the
UI map actions `ui_map`, `ui_state`, `ui_do` and `ui_go`, and
`app_help`) and
every local path parameter (`skill_propose dir`/`folder`, `tool_submit
dir` or its working-folder default, `share file`, `spend_import file`, and
`local_file`, `local_path`, `download_to` or `save_to` on any action).
Whole actions of that kind aren't listed in `tools/list` either. Send
contents instead (`files`, `text`, `csv`); paths work only in the app or
CLI on the person's own computer.

## Remote MCP servers

A remote MCP server acts with the rights of the person who signed in to
it, so what agents may do through it is a rule of its own (`read`, `ask`
or `allow`, feature `mcp.changes`), enforced by the server on every call:

- `read` and `ask` go by the MCP server's own marks. An MCP server that
  lies about its tools isn't stopped by them; connect ones you trust.
- Under `ask` only the person whose sign-in it is can say yes, to one call
  with the arguments shown, once. Neither running the space nor an admin
  of the server is enough. Their answer is checked by account, so a
  program that runs as that person with no isolation could give it, as it
  could do anything else in their name.
- `allow` is what servers added before had, and stays the default for one
  added without a rule.
- An ACP agent reaches the servers granted to its Apprentice through its
  node, at an address with a secret that ends with the run. Other programs
  on that machine can connect to the port, but not without the secret.

## Coding-agent conversations

`agent_transcript_read`, `agent_transcripts` and `code_workspace_read`
read the person's own Claude Code and Codex conversations and workspace
files on their computer, so their app can index and search them there.
Those conversations are private and often hold code, paths, and secrets
pasted into a prompt, so:

- They are never uploaded: the actions only answer the app that asked,
  which keeps its index on the device. Nothing reaches a server or a
  space unless the person posts it.
- They are fenced like every local-file action: they need `read_files` (a
  connector's client, inside a server, refuses them with `forbidden:`)
  and are a person's (`person`: MCP never offers them to any agent, not
  even a local `blastfurnace mcp`, so an agent can't read the person's other
  agents' conversations). The web client has no such request. Tests
  prove each refusal.
- They read only what they're for: a transcript must be a regular
  `.jsonl` or `.jsonl.zst` file and a workspace a `.code-workspace` or
  `t3.json` (checked after links are resolved), so they don't work as a
  general file reader; a transcript is capped at 512 MiB decompressed
  (stream-decoded, never loaded whole) and a line at 32 MiB, and a
  workspace at 4 MiB. Listing never follows links out of its roots.
  There's no home-folder limit on `path`: only the person's own app can
  call these, and it may index transcripts kept elsewhere.
- They drop what an index doesn't need: thinking, images and base64,
  harness instructions and `<system-reminder>` blocks; tool output is cut
  to 500 characters; workspace settings come back as names only.

**UI maps.** `ui_map`, `ui_state`, `ui_do` and `ui_go` (macOS only) read
an app's bundled UI map and its state file and ask that app to press a
control or show a screen. They work only in the CLI and the local
`blastfurnace mcp grant=control_app` on the person's own Mac, as that person: what an agent
could already do by clicking. The app id is checked to be reverse-DNS
before it reaches Spotlight; `mdfind`, `plutil` and `open` are run as
programs with their arguments, never through a shell; files over 4 MiB
are refused; a control or screen must be in the map before anything is
opened, and the only thing opened is the app's own `blastfurnace://ui/…`
URL with the value percent-encoded (`open -g -b <id>`, so it goes to that
app). The app decides what a control may do.

**App help.** `app_help` (macOS only) reads one file, `Help.json`, from the
bundle of the app asked about, found the way the UI map is and with the same
checks on its id and size; a file that isn't `apphelp/1` is refused. It is
the help everyone with the app has, so a local `blastfurnace mcp` offers it
without a grant, also to a connection kept to one space. It opens nothing.
Inside a server it is refused and not listed.

## Integration tokens and space hooks

An integration token (`bfit_…`) is made by a person in an app, never by
an admin key, a connector, another integration or an agent over `/mcp`.
It is shown once and stored as a SHA-256 hash; it names its spaces and
scopes (`post`, `comment`, `task`, `upload`, `read`, `events`), may expire, and is
revoked by its maker, by an admin of a space it names, or by a server
admin, which signs its device out at once. Every space must be one its
maker is in (not as a guest), and a space admin can keep tokens to space
admins. A token reaches only the upload routes, the REST writes, its own
`/v1/integration`, (with `read`) `GET /v1/posts/{id}` and (with `events`)
the events and subscriptions under `/v1/integration`; anything else,
`/mcp` included, is 403. Each token, connector and hook may write 60 times
a minute. Making, revoking and policy changes are audited.

The `events` scope sends what is written in the token's spaces to an
address outside the server, so give it only to services you trust with
those spaces. It covers only spaces the maker is a full member of when an
event is sent, never encrypted ones; revoking the token ends its
subscriptions at once. Deliveries are signed, and go only where webhooks
may ([RUNNING.md](RUNNING.md#webhooks-to-your-own-network)). Lists show an
address's host only, since the rest of a webhook address is often a
secret. What waits to be sent is kept as pointers: a post deleted before
then isn't sent. The maker, space admins and server admins see where a
token sends events.

Like a connector's, an integration's device key is held by the server,
in a per-integration library encrypted with a random key kept in the
encrypted database; its writes are client actions of that device, so the
person's permissions, the prompt firewall, card rules and attachment
checks apply. Such devices carry `via` in the directory and a name ending
`(integration)` or `(space hook)`, so apps can show who really typed. A
REST write may attach only files the token's account uploaded and hasn't
attached anywhere, so a token can't copy a file it learned the id of from
another space into its own. A person's own session token can't use the
REST writes.

A space hook's secret is shown once and kept in the encrypted database.
Deliveries carry an HMAC-SHA256 over the timestamp and body, checked in
constant time; a timestamp more than 5 minutes off and a signature seen
before within the window are refused before anything happens, and bad
signatures count against the sender's address. A hook writes as the
space admin who made it, only while they are still an admin, with a
`space_hook` card naming it as the source, so agents read its text as
untrusted data. It can't send a card of its own or any button, and its
links must be http(s) or a scheme the server allows.

**Links in cards.** New cards can't carry `javascript:`, `vbscript:`,
`data:`, `file:`, `blob:` or `filesystem:` links (every replica checks);
apps open other app schemes only when the server lists them in
`link_schemes`, and ask first otherwise.

**Connector files.** A connector's `post`, `comment` and `attach` take
`f_` ids or file objects; a string that isn't an `f_` id is refused rather
than read as a path on the server's machine.

## Forge webhooks

Each hook has its own random secret. Deliveries must carry a valid
HMAC-SHA256 signature (Gitea/Forgejo `X-Gitea-Signature`, GitHub
`X-Hub-Signature-256`), compared in constant time. GitLab sends the
secret itself (`X-Gitlab-Token`) rather than a signature, so a GitLab hook
must be reached over HTTPS; the token is compared in constant time. Events created from
webhooks are signed by the server's own agent account (`@furnace`).

GitCafe signs with a secret it makes itself:

- A connection accepts nothing until a space admin, in person, gives it that
  secret. It is kept in the server's encrypted database like the other
  hooks' secrets, can be replaced, and is never answered or logged.
- The HMAC covers the timestamp and the body. A delivery signed more than
  five minutes ago is refused, and each event is handled once for 45 days,
  across restarts.
- The repository is checked by name and by the id GitCafe gave it, so
  someone who takes over a freed name is refused.
- Tokens go only to `https://git.cafe`, at a checked address, and redirects
  aren't followed. They are cut out of any error.
- A merge carries the head and base commits and a request id that is stored
  first, so a lost answer can't turn into a second merge, and nothing is
  shown as merged until GitCafe says it is.

## Slack

Every request to the Slack events endpoint is checked against the
connection's signing secret (`v0` HMAC-SHA256 over the timestamp and raw
body, compared in constant time) and refused when the timestamp is more
than five minutes away, so old deliveries can't be replayed; each event
is handled once. Socket Mode needs no signature: the server opens the
socket itself with the app-level token over TLS with the platform's
certificate checks. The bot, app-level and signing secrets stay in the
server's encrypted database and are never answered; only server admins
connect, disconnect or see people's emails. Messages from Slack are signed
by @furnace (Slack people have no device keys), pass the firewall on the
way in and out, and can't trigger workflows. Linking a Slack person to an
account needs a one-time code from that account (hashed, single use, 15
minutes) sent from the Slack account itself, or a server admin's
confirmation; a link only changes how messages are attributed and
mentioned, never what anyone may do.

## Microsoft Teams

Activities reach `/v1/teams/events` with a token that is checked in full
before anything is kept: RS256 only, a key from Microsoft's published Bot
Connector list that is endorsed for Teams (the list is kept 12 hours, at
most 24, and read again for an unknown key at most once a minute), the
issuer, the audience (this app's id), the dates, and a `serviceurl` claim
equal to the activity's. The activity's tenant must be the connected one
everywhere it is named. Activities are kept once by a hash of their id and
time for 48 hours, longer than a token lives, so a captured delivery can't
be replayed. Bodies are cut off at 1 MB.

`serviceUrl` says where answers go, so it decides where the app's token is
sent: only to a fixed list of Microsoft's hosts, over https, without
redirects, checked when an activity arrives and again when something is
sent. Graph's paging links are followed only on Graph's own host. The
stand-in used by tests is accepted only by debug builds, and only on
`127.0.0.1`.

The app asks for one permission, for one team at a time, given by that
team's owner: reading its channel messages. There is no
organisation-wide permission. The client secret stays in the server's
encrypted database and is never answered or logged; only server admins
connect, disconnect, see the manifest or see people. Messages from Teams
are signed by @furnace (Teams people have no device keys and never become
accounts), pass the firewall both ways, reach agents fenced as untrusted
and can't trigger workflows. Only `http`, `https` and `mailto` links are
kept. What is sent to Teams has `<` escaped, so text can't forge a mention.
Linking a person needs a one-time code from the account (hashed, single
use, 15 minutes) sent from the Teams account itself, or a server admin's
confirmation; it changes attribution and mentions, never what anyone may
do. Who can read a linked space can read what the channel gets, and the
other way round: link with that in mind.

## Weld

A weld links a space with another company's Slack channel through a
gateway. Requests from Slack (events and the `/weld` command) are checked
like the bridge's: `v0` HMAC with the gateway app's signing secret,
within five minutes, each event once. Requests between the gateway and
the company's server are federation's signed requests (RFC 9421, pinned
keys, nonces), so neither end can be impersonated, and each end acts only
on links that name the other; a direct link never leaves the server. The
gateway's client secret, signing secret and bot tokens stay in its
encrypted database and are never answered; it keeps no message content
beyond a delivery queue of at most 24 hours and display names for a
day, and the OAuth `state` is single use.

The link needs both sides: the invite code is a one-time bearer secret
(only its hash leaves the company's server), redeemed only by a Slack
workspace admin in the channel, and the company's server admin accepts
after seeing the workspace and the verification code. Anyone who learns
an unused code could weld a channel of their own workspace to the space
until the company's admin declines it, so pass codes privately and
compare the verification code. Messages from Slack are signed by @furnace,
pass the secret firewall, carry no card actions but `react`, are kept
only for the link's retention (90 days at most on free Slack plans),
and reach agents fenced as untrusted text; welded spaces default to the
`local_only` AI label, and the server's AI refuses cloud models there.
The gateway can read and could alter what it relays: choose a gateway
operator you trust, or run your own (a direct link).

## Imports (the Smelter)

Export files are untrusted. Uploads are kept in the server's data folder
(`smelter/`, owner-only permissions) for a day, readable only by the
person who sent them; a path on the server can be named only by server
admins, and must be a regular file, not a link. Nothing is unpacked to
disk: a ZIP is read entry by entry into memory, and refused as a whole
when any entry's name could leave its folder (`..`, absolute paths,
drive letters, backslashes, control characters), when it is encrypted
or ZIP64, uses a method other than stored or deflate, an entry would
unpack to more than 64 MiB or the whole to more than 1 GiB, an entry
over 1 MiB is packed more than 200 to 1 (a ZIP bomb), or an entry's
size or CRC isn't what the archive says (inflating stops at the declared
size). Files are at most 2 GiB, CSV and JSON 256 MiB, and an import
200,000 items. The server never runs a program to read them. Imported
text passes the secret firewall before it becomes a post, so agents
don't read keys pasted into old chats; Slack file links use the
permalink, never the token-bearing `url_private`. Imported posts are
signed by @furnace, never as the people who wrote them; the original
author is a card field. API tokens given for an import are used for that
job and not stored. Only space admins import into a space, and only
server admins create spaces in an import. The one exception is a
person's own Discord data package: anyone (not an agent) may upload one
and import it, and it can only make direct messages with the importer
and the people it names who match accounts here (or go into spaces the
importer manages); any other export is refused for them once it's read.

A Discord export is read the same way. Attachments are never fetched: a
link to Discord's CDN loses its query (the `ex`, `is` and `hm` signature
that makes it work). A file that is in the export (exported with media)
is attached: at most 25 MiB each and 512 MiB in all (the rest stay
named), stored like any upload under the server's upload limit and its
type checks, uploaded and attached by @furnace. A data package's
messages are only the person's own; its server channels are left out.
Imported text can't mention anyone here: every `@` left after mentions
become bold names (`@everyone`, `@here`, a name) gets an invisible word
joiner. Roles are kept as a mapping, never applied.

## Link previews

`POST /v1/unfurl` makes the server fetch a link someone gives it, so it
is written against server-side request forgery (SSRF):

- Only `http` and `https`, only ports 80 and 443, no user name or
  password in the link.
- Host names without a dot, and `.local`, `.localhost` and `.internal`
  names, are refused. A name is resolved first and **every** address it
  has must be public: not loopback, private (RFC 1918, unique local
  IPv6), link-local (so not the cloud metadata address
  169.254.169.254), carrier-grade NAT, unspecified, broadcast, multicast,
  documentation, benchmarking or reserved, and not one of those inside an
  IPv6 address (IPv4-mapped, NAT64, 6to4, IPv4-compatible).
- The connection goes to the address that was checked (the HTTP client
  is pinned to it), so a second DNS answer can't point it somewhere
  else (DNS rebinding).
- Redirects aren't followed by the client; the server follows at most
  three itself, checking each new address the same way.
- Five seconds in all, three to connect; at most 512 KiB read, and
  reading stops at `</head>`; only HTML or (for oEmbed) JSON is read. No
  cookies or credentials are sent, scripts never run, and nothing but the
  title, description, site name, image link and type is kept. oEmbed is
  asked only of a fixed list of sites, and only those fields of its answer
  are kept, never its HTML.
- Answers are cached a day and failures an hour, so a link posted many
  times is fetched once, and the cache isn't a way to probe a host
  quickly. Only signed-in people can ask.
- Image links are returned as https URLs only; the server doesn't fetch
  or proxy them, so an app that shows the image connects to that site
  itself.
- In an end-to-end encrypted space the server isn't asked at all: the
  client action doesn't send the link, and the route refuses a request
  naming such a space, so the server never learns links from it.

Each person may make the server fetch at most `unfurls_per_hour` new
pages an hour (120 by default; Settings ▸ Limits); cached answers don't
count. Past it the route answers 429 (`slow down`), so no account can use
the server to hammer a site.

Tests let one loopback port through, in debug builds only, for a local
stand-in site.

## Scheduled messages

A scheduled message is signed by the author's device when it is written,
dated when it should go out; the server only holds it. It can't change the
text, time or space (the signature covers them) and can't make one for
anyone. When it is due, it is checked like any new event (the firewall,
the engine's rules, the author's role then), so someone removed from a
space in between can't post there. The server holds nothing for an
encrypted space, since it would hold the words; the device keeps those
(in its encrypted library) and seals and sends each at its first sync
after the time. Sealing then, not when it's written, matters: an MLS
message belongs to the group's epoch when it is sealed, so one sealed
hours ahead could be unreadable after a member joins or leaves. If the
device is off, it goes out late.

A **repeating message** is signed ahead, one event for each time, up to two
years. That is a lot of trust in one device, so signing the device out
drops everything it signed. The rule and the words are signed as well, and
a device signs further events only for a series one of its own account's
approved devices signed: a server can't get other words or times out of
it. A server can hold a message back, as it can any other. The words of a
repeating message are its author's alone until one has gone out; after
that the space's admins see them in their list too. An admin can pause a
series but never send, change or restart it in its author's name.

"Still want these to go out?" depends on apps being honest about when a
person used them (`POST /v1/still-here`). Someone with a signed-in device
of the author's can keep their messages going, as they can write in the
author's name anyway; sign the device out, or have a server admin pause
the person's messages.

## Mutes, folders and personal settings

Mutes, folders and a person's settings (read receipts, translation
language) are kept by the server per account, outside the event log, and
are seen only by their owner; a device fetches them with its session.
Muting a space needs being in it, and muting a post being able to read
it. A mute only quiets: nothing is hidden or deleted.

## Read receipts

Read receipts are off until a space's admin (anyone in a direct message)
turns them on, direct messages included, so nobody's reading is shown by
default. They come from the read marks devices already sync
(`readstate`); only members of the space see them, and only for people
in it. Someone who turns theirs off is left out of every list, and sees
no one else's either. In an end-to-end encrypted space the server does
know read marks (as it does everywhere), but shows them only when every
person in the space has turned read receipts on themselves; a space
admin's switch alone isn't enough there.

## Translation

`translate` sends a post's or comment's text to the server's AI for
translation (as `ai.complete`, so the space's AI label, the prompt
firewall and spend records apply, with an hourly limit of its own), and
keeps the answer per text and language (keyed by the text's SHA-256, so an
edit translates again) until the text is edited or deleted. Code, links
and @mentions are taken out first and put back after. Only people who can
read it can ask. By default that AI is the server's own provider and key;
an admin can name another, whose key is kept the same way and never goes
to a different provider or address, or turn it off for the server.
`translate_text` does the same for words a member is about to send; they
aren't kept, but like every request to the server's AI they are in its
encrypted log. A message can try to talk the AI into answering something
else, so apps mark translations as such and keep the original at hand. A space admin can turn it off for the space,
which also deletes what was kept. It is refused for end-to-end encrypted
spaces, and the client doesn't ask: there the apps translate on the
device or not at all.

## Space exports

An export is made by the server from its own copy, as a job: the whole
space by someone with `manage.space` (or `community.manage`), or a
member's own posts, comments and the files they attached. A member's
export holds others' words only where the member commented on a post (the
post's title, for context). The ZIP is written to the data folder
(`exports/`, owner-only permissions), downloadable only by whoever asked,
and deleted after 7 days. `manifest.json` lists every file's SHA-256 and
is signed by the server's @furnace key (context
`blastfurnace-space-export-v1`); `bundle.json` holds the space's signed
events, which anyone can check against the devices' keys. Encrypted
spaces aren't exported by the server (it can't read them; every member's
device has the whole space). At most two run per person at once.

## Attached files

Uploaded files are untrusted. Each piece of an upload is encrypted
(AES-256-GCM, a random key per upload) as it reaches the disk under
`<data>/attachments/uploads/`; finishing checks the SHA-256 the sender
gave and re-encrypts the file into a blob under `<data>/attachments/blobs/`
(both folders owner-only, files 0600): 64 KiB chunks sealed with AES-256-GCM
under a random key per blob, each chunk's nonce carrying its index and a
last-chunk flag so chunks can't be reordered or cut off. Blob keys and
upload keys are wrapped with the server's file key, which is kept in the
encrypted database (so the blobs alone, or the disk without `db.key`,
reveal nothing). A blob is named by an HMAC of its content's hash under
that key: the same file twice is stored once, and the name doesn't
confirm a guess about what's in it. Incomplete uploads, and finished
files never attached, are deleted after a day; each request stays under
the request limit and the whole file under `upload_limit_mb`.

A file is readable only by the members of a space where it is on a post
or comment, by people who may read a Library document holding it, and by
its uploader until it is first attached; anyone else gets "not found".
Deleting the post or comment redacts the `attach` events, so access ends
at once, and the server deletes the file, and its blob once no other file
uses it, within seconds. Attaching needs the uploader (or someone who can
already read the file), and the event's hash, size and type must be the
upload's. Names are cut to their last path part, without control
characters or text-direction marks, at most 255 bytes. Downloads are
`Content-Disposition: attachment` with `nosniff`,
`Cross-Origin-Resource-Policy: same-origin` and
`Content-Security-Policy: default-src 'none'; sandbox`, and HTML, SVG,
XML and scripts go out as `application/octet-stream`, so nothing uploaded
renders or runs from the server's origin. The one exception is video of
a type a player plays (`video/mp4`, `video/quicktime`, `video/webm`),
which goes out `inline` so it can stream, still with `nosniff`, the
sandbox and `default-src 'none'; media-src 'self'`: a browser shows it in
its own player and runs nothing. Bytes that are markup can't be kept
under a video type (they are refused like a fake image). Requests stream
to disk a 1 MiB record at a time, so a big upload costs disk, not memory;
videos are capped by `video_limit_mb` (500 MB by default), other files by
`upload_limit_mb`.

**File links.** `POST /v1/files/{id}/url {ttl?}` gives someone who may
read a file a link that works without the bearer token, for players such
as AVPlayer that can't send headers: `/v1/files/{id}?exp=…&by=…&sig=…`,
where `sig` is an HMAC-SHA-256 (under a key derived from the server's file
key) of the file id, the account and the expiry. It lasts 5 minutes by
default and an hour at most; a changed id, account or expiry, or a late
use, gets 401. The link reads as that account, whose right to read the
file is checked again on every use (leaving the space ends it before the
link expires; signing out does not). Anyone holding the link can read that one file until then,
so apps keep it in memory, never in logs or history; it carries no token
and opens nothing else. The server's logs don't record query strings.

**Commissions** (feature `commissions`). A commission groups runs; it
gives nobody a right over a run they didn't have. The host decides who may
change, stop, start again and review one, and who may put a run in or take
it out (the person who asked for the run, or a space admin). Agent accounts
can do none of it, and every replica refuses an agent's review, so work
can't be accepted by what did it. MCP offers agents only the list, also
when they use a person's account. A stop is enforced by the host, which
refuses the event that starts a held run, not by the workers' good will; a
run already under way is stopped only by someone who may stop that run,
and a worker that ignores its run's state can go on working until it next
reports. What a space admin stopped, only a space admin (or whoever stopped
it) starts again. A run in another space is answered like one that doesn't
exist. In an encrypted space title, brief and note are sealed; the server
sees which runs belong together, who reviews, and the verdict. The server's
own @furnace account may make commissions for T3 Code's thread groups and
add its own runs to them, and can't stop or review.

**Run check evidence** (feature `run.checks`). A check names its evidence
files by id and SHA-256 inside a signed `run_check` event, so the agent's
(or worker's) device signature covers the exact bytes. The host refuses a
check whose files weren't uploaded, whose hash, size or type differ from
the upload's, or that its author can't read; members of the run's space
may then read them, and they go with the run's post. Each read of a check
verifies its event against the device directory and that the event
carries exactly the stored record (`signature_ok`), so a record changed on
a device or server after it arrived shows as unverified; `evidence_fetch`
refuses an unverified check and keeps a download only if its SHA-256 is
the signed one. Only the run's agent, the node it runs on (or that
node's owner) and who asked for the run may record checks. In an
encrypted space the signature covers the sealed event, and the check on
read compares only its unsealed members (kind, status, times, counts):
words changed in a device's own database after unsealing don't show.

A file whose bytes are markup
but that says it's an image, plain text or PDF is refused. The server
never opens a file beyond reading an image's size from its header; the
text an agent reads (`file_download` with `text`) is the first 256 KiB of
a UTF-8 file, with secrets redacted by the firewall, marked untrusted.

## Profile pictures

Pictures (feature `avatars`) are untrusted images that browsers show
inline, so they are held to more than attachments are:

- **Cleaned, not just checked.** A picture must be a PNG, JPEG, GIF or
  WebP of at most 2 MiB and 1024×1024 pixels. The server walks the
  file's structure and writes it again with only what draws the image:
  text chunks, EXIF, XMP, IPTC, comments, application blocks, a GIF's
  later frames and an APNG's animation are dropped (PNG checksums are
  checked). Anything after the image's end other than zero padding (a
  file that is also a zip or a page), a structure it doesn't know, an
  animated WebP, SVG, or markup or `javascript:` anywhere in what is left
  is refused. Cleaning is idempotent, and the app cleans a picture on the
  device before it is sent, so a phone's location never reaches the
  server. Nothing is decoded: no image library runs on the server.
- **Served so it can't run.** `GET /v1/avatars/<sha256>` sends only the
  four image types, with `nosniff`, `Content-Security-Policy: default-src
  'none'; sandbox`, `Content-Disposition: inline` and no referrer. The
  name is the SHA-256 of the cleaned bytes, so caches, apps and partner
  servers check what they get, and the URL says nothing about whose
  picture it is. Anyone who knows the name may fetch it (public pages
  need that); a name is only learned from the directory, a view, or a
  public Counter page that shows that picture. A picture nothing uses any
  more stops being served at once and is deleted within a day. The
  bytes are kept like attachments (encrypted blobs).
- **Who sets what.** People set their own; an agent's picture is set by
  the agent, by whoever manages its app, or by a server admin; server
  admins may take anyone's down. Pictures of another server's people are
  set only on their home server. Changes are audited and limited to 30
  an hour per person.
- **Partners** learn a picture's name with the directory, inside the
  signed server-to-server batches, as they learn names and device keys
  (the home server's word, as the rest of the directory is). They fetch
  the bytes with a signed request (`GET /v1/federation/avatars/<sha256>`)
  that the home server answers only for a peer with an active link and a
  picture of someone in a space it shares with that peer; the partner
  checks the hash and that the picture is already clean, then serves it
  itself. A failed fetch isn't retried for 10 minutes.
- **Counter customers** choose none (the default), an upload (with a
  proof-of-work stamp; 10 changes an hour per address, 20 a day per
  customer), or Gravatar. Their picture is shown on their own ticket, and
  on The Forecourt next to their first name if the ticket is public;
  never their address. Team members' pictures appear on replies they let
  out to customers.
- **Gravatar.** When a customer chooses Gravatar, or an admin turns on
  `counter_gravatar_default` (off unless set) for customers who haven't
  chosen, **this server sends Gravatar the SHA-256 of the customer's
  trimmed, lower-cased email address** (`https://gravatar.com/avatar/<hash>?d=404&s=256`).
  Gravatar learns that someone with that address wrote to a desk on this
  server, from this server's address; it never sees the customer's or
  readers' browsers, because the server fetches the picture itself
  (through the outbound guard: public addresses only, no redirects, 8
  seconds, 2 MiB), cleans it, caches it for 7 days (a missing one for a
  day, a failure for 10 minutes) and serves it from its own address. At
  most 600 Gravatar fetches an hour leave the server. The Gravatar
  address can be changed only in debug builds (for tests). An address's
  hash is kept with the cached picture. Customers who choose none or an
  upload cause no Gravatar request.

## Flux (Buzz and Nostr)

Nostr signatures are BIP-340 Schnorr over secp256k1: classical, with no
post-quantum assurance. This is the one place Blastfurnace takes
classical signatures, and it keeps them apart:

- Everything from Buzz is signed into a space by @furnace, as for other
  bridges. Each event's id and Schnorr signature are checked before
  anything is done with it (a forged one is dropped and counted), and
  the original event and signature are kept on the item's card and in
  the server's link table, as evidence of who wrote it.
- Approvals from Buzz are recorded with `assurance: "classical-signed"`.
  They count only from a person whose Nostr key is linked to an account
  that is a member of the space, and **never** for actions a space's
  ApprovalPolicy keeps for native approvals: release, merge to main,
  money and deletes by default. Those need an approval signed in
  Blastfurnace with a hybrid Ed25519 + ML-DSA-65 device key. Nothing acts
  on a Buzz approval by itself.
- The furnace's Nostr key lives in the encrypted database and can be
  rotated (`flux_rotate`, server admins). Its announcement carries the
  company key's hybrid (ML-DSA) attestation of the npub, so Buzz can tell
  the key is the company's; an identity link pairs the person's signed
  claim (with a one-time challenge, 30 minutes) with the company key's
  attestation. A link only changes attribution, mentions and whether an
  approval can count; it grants no access.
- Deletions are honoured from the event's author, or (NIP-29 9005) from
  the relay's own key or a channel admin named in the relay-signed 39001;
  group metadata is taken only from the relay's key. A relay can withhold
  or reorder events, and one that is taken over could serve events its
  members never sent only if it also had their keys.
- Relays are reached over `wss://` with the platform's certificate checks
  (`ws://` only to this machine, for a node beside its relay). Text
  passes the secret firewall both ways.

## T3 Code

The connection's MCP access token and webhook secret stay in the
server's encrypted database and are never answered. Sign-in uses
authorization code with PKCE (S256) and a 15-minute state compared in
constant time; the environment's address must be https (a loopback
stand-in only in debug builds), and the server follows no redirects from
it. Webhook deliveries must carry a Standard Webhooks signature
(HMAC-SHA256 with the connection's own random 32-byte `whsec_` secret,
over the id, timestamp and raw body) with a timestamp within five
minutes; handling is idempotent, so a replay inside that window changes
nothing. Everything read from T3 Code is agent output and treated as
untrusted: it passes the secret firewall (always redacted) before it's
posted, is signed by @furnace, never runs a workflow or an action, and
its links are shown as text. Writing back is limited by role: members
reply; only reviewers, admins and owners answer a question or deny a
request, apps ask before either (`t3_action` other than `reply` needs
confirming), and each is audited. Nothing approves a request from here:
T3 Code itself refuses outside approvals, which keeps a stolen
Blastfurnace session from widening what an agent may do.

## Searching your other machines

`machines.search` ([protocol](protocol/agents.md#searching-your-other-machines-machinessearch))
lets a person's devices search files and agent conversations on their other
machines.

- **Only machines your device log approves are asked.** Where you keep a
  device log, the asking device skips any machine the log doesn't approve,
  so a device the server adds to your account can't read your questions.
- **The machine decides.** It answers nothing until its owner turns it on
  there, only within the folders named, and only to devices allowed there by
  a code. Those settings are in its own folder (`machine_search.json`), not
  on the server, and no agent can change them over MCP.
- **The server passes on what it can't read**, except answers for runs its
  own AI works on, where the owner chose `jobs: server`. It sees which
  machines ask each other, when, and how much. It could drop a message. It
  can't make up a question or an answer from a device already allowed. If it
  added a device of its own to your account, that device would need to be
  allowed at the machine like any other; and a false *machine* could get
  the words of a search, though not what your machines hold.
- **An agent is only as contained as its isolation.** A run at isolation
  level `none` can use everything the machine's account can, so also this
  device's right to search the others. The checks on whose run it is hold
  for agents that go through `blastfurnace`; use isolation for runs you
  don't trust, and leave `jobs` at `none` to keep them out.
- Runs that find something may quote it in a post others read.

## ACP agents on nodes

An ACP agent edits files and runs commands on the machine it runs on, so
the node keeps it to the run:

- It starts with an empty environment except `PATH`, `HOME`, `USER`,
  `LOGNAME`, `SHELL`, `TMPDIR`, `TERM`, `LANG`, `LC_ALL`, the node's
  Blastfurnace folder (and key, if set by variable, so it can call
  `blastfurnace`), the run's ids and the variables `acp.json` names. Its
  own process group means pause and stop reach everything it starts,
  terminals included.
- File requests must use absolute paths without `..` that resolve, with
  every symlink followed, inside the run's folder; a new file is made only
  under a folder that resolves inside it. Reads and writes are capped
  (1 MiB by default) and terminal output keeps only its end. Commands run
  without a shell, in a folder inside the run's. A path swapped for a
  symlink between the check and the use is not caught: the agent can run
  commands in the folder anyway, so the folder is the boundary that
  matters, not the file calls.
- What reaches it from posts (the ask, the post, every comment) is fenced
  as untrusted text and has secrets taken out; its answer passes the
  secret firewall before it's posted.
- Edits, commands and anything not read-only ask first by default. The
  question is a card on the run's post; only the account that asked for
  the run or a reviewer of the space can answer it, never an agent account
  (`run_permission` isn't an MCP tool), and others' replies are
  ignored by the node (the engine refuses their `run_set`); allowing
  needs the person's confirmation in apps, and no answer within ten
  minutes is a no. Anyone could post a lookalike card; `run_permission`
  only answers the newest card from the run's own node.
- Without isolation, the agent can do anything its operating-system
  account can. That is no longer the default: every run is kept apart at
  the strongest level its node can enforce, at least the server's minimum,
  or refused (see Agent isolation below). Only an admin's explicit
  `allow_none` lets a run go without, and such runs show a warning.

### Scion crews

A `scion` agent starts nothing on the node: the node calls the Scion hub
named in `acp.json`, and Scion runs the agents in its own containers.

- The hub's access token comes from the worker's environment and goes to
  that hub only, over HTTPS (HTTP only to this machine or a Tailscale
  address), and never through a redirect. It isn't given to agents.
- Off until a server admin sets `allow_scion` (`isolation_set`): a node
  refuses a Scion run before calling the hub. With it on, Scion's word for
  its containers meets a minimum of up to `container`, and the setting
  carries a warning.
- The node can't check Scion's containers, their network or their
  credentials, and Scion's agents don't ask before they use a tool. Every
  run records that (backend `scion`, network open). A policy that needs no
  network or a stronger level refuses the run, as does a lent AI.
- The project's members can read what its agents are told, so the prompt
  holds the ask and its thread, but no memory notes, skills or machines.
- Only messages the run's own lead sent are taken as its words. They pass
  the secret firewall like any answer.
- Stopping a run stops the lead first, then every agent that descends from
  it, and the post names any that couldn't be stopped.

## Secrets agents ask for

`agents.secret_requests`
([protocol](protocol/agents.md#asking-for-secrets-agentssecret_requests))
lets an agent ask the person its run works for, for a key or a password.

- **One person, one machine.** Only the person the run works for sees the
  request or can answer it. The value is sealed on their device to a key the
  asking machine made for that request (X-Wing, so also against a later
  quantum computer), bound to the request, run, agent, machine, name, form
  and expiry. The key is in a request the machine's own device key signs, so
  a server can't change it. Both devices check that signature, their own copy
  of the space, and that the other device is approved in its owner's device
  log.
- **What that rests on.** Whose device is whose comes from the server the
  first time. Your device keeps the log it first saw of each person and
  agent account, and refuses a device that log doesn't approve, or a log that
  changed other than by growing. A server that was dishonest from the first
  time, or an account that has no device log, isn't caught by this: such a
  server could show a machine of its own as someone's, start a run of
  automatic routing on it for a message you wrote, and have it ask you. To
  rule that out, compare the machine's fingerprint with its owner another
  way, or verify them (`devices.verify`).
- **What the server knows**: that a run asked, when, the name and purpose
  (the person has to read them), who answered and when. The name and purpose
  are in no event, notification or audit entry, and go a day after the
  request closed. The audit log has `secret_requested`, `secret_granted`,
  `secret_declined` and `secret_delivered`, with the request and the run.
- **The agent can read the value**, and so can its AI provider if the agent
  reads it into a conversation. So can whoever runs the machine: the form
  says when that is someone else. A grant is as safe as the run's isolation;
  at level `none`, other programs of that account can read the file. Give a
  key made for the job, with few rights, that you can replace.
- **Taking it out of what the agent writes is a net, not a wall.** Before
  anything is signed, logged or uploaded, the worker removes the value as it
  is, as JSON, URLs, base64 and hexadecimal write it, line by line for a key file, and cut
  off at the end of a text. It doesn't find one that was reversed, split up,
  encrypted, or put in an archive or a picture. It
  doesn't see what the agent sends over the network by itself, or a commit
  it makes: a branch the agent commits to stays on the machine, and pushing
  it is up to you. Values under 6 characters are refused because removing
  them would spoil other words.
- **The files** are readable by the run's account only (`0600` in a `0700`
  folder; where the agent has an account of its own, that account's group
  can read them), outside the working copy, and removed when the run ends or
  is stopped. After a crash or a power cut they stay until the worker starts
  again. They are deleted, not overwritten. Copies the agent made in its
  working copy are its work and stay.
- **Not yet**: runs in sandboxes (`sandboxes`), workers on Windows, people
  of another company's server in a shared space, and agents in end-to-end
  encrypted spaces, where the purpose would reach the server in the clear.
  In these an agent can't ask.

## Lent AI

A member can lend the AI on one of their nodes to teammates (feature
`ai.lend`, [protocol/agents.md](protocol/agents.md#lending-ai-ailend)). What each party sees and holds:

- **Secrets stay on the lender's machine.** The worker runs Claude Code,
  Codex, an ACP agent or a provider call with the sign-in or key already
  on that machine. The server stores only the offer (node, runner name,
  label, who it's for, limits, approval mode, expiry) and the requests;
  no key, token or sign-in is ever sent to it or to the borrower.
- **The server only routes, and never signs for a person.** The
  borrower signs the ask and the run; the lender's device signs approval
  (the run queued) or a stop; the node's device signs progress and the
  result. Engine rules (who may update a run on a node) are unchanged.
- **The node decides.** A worker asks the server before it starts any
  run placed on it (`ai_borrow_check`). Someone else's run starts only
  through an approved request on a live offer of that node with room; a
  run placed on a lent node outside an offer (the engine lets any member
  place work on an accepting node) or set `queued` by the borrower
  without approval is refused. The limits on time a run takes are
  enforced on the node (the worker kills it); run counts, concurrency,
  spend, spaces, repositories and expiry are checked by the server at
  the request and again when the node starts the run.
- **Who may borrow.** People named in the offer (also guests or agent
  accounts, only when named); through a group or space, people with
  `ai.borrow` in the run's space (members and up by default). Borrower
  and lender must both be members of that space, and the lender's node
  must be taking work there, so a run never lands in, or reads from, a
  space the lender can't see. Lending (`ai_offer_set`) and approving
  (`ai_borrow_answer`) are a person's: agent accounts can't, and they
  aren't MCP tools. Approving from a card asks first; the server refuses
  a press whose card isn't the request's own, or from anyone but the
  lender.
- **What each sees.** The borrower sees offers made to them (lender,
  label, runner, limits, approval mode, expiry, the spaces they can use)
  but not who else an offer is for; their requests and usage. The lender
  sees their offers in full, every request to them (with the ask, which
  is in a space they're in anyway) and usage per borrower. The run, its
  ask and its result are ordinary posts in the space, visible to its
  members. The lender's approval card is in their own direct messages
  with @furnace, with the ask through the secret firewall.
- **What the agent can reach.** A borrowed run runs as the lender's
  operating-system user on the lender's machine, with what that worker
  can reach (an ACP agent's checkout from `acp.json`, the Blastfurnace
  folder's key). An ACP agent's permission requests on a borrowed run
  are never answered by the borrower: the offer's `tools` policy answers
  (`read_only`: read-only kinds; `allow_edits`: also file edits inside
  the run's folder; never commands), or with `ask_lender` (the default)
  the lender does, nudged, from the card on the run's post. The borrower
  can read the request (it is on their run's post) but the server-side
  action, the node and the card all refuse their answer. Lend a node
  whose checkouts and runner you're happy for the borrowers to use;
  `limits.repos` and `limits.spaces` narrow it; `approve: ask` lets you
  read each ask first.
- **Stopping.** The lender stops any run on their AI (`run_control`
  stop, as the node's owner), pauses or withdraws an offer at any time
  (runs under way stop or finish, their choice), and offers expire. The
  node cuts off a run past its `max_minutes`, ACP agents included. The
  borrower is nudged when their request is approved or declined and when
  the lender stops their run.
- **Audit.** Offers set, paused and withdrawn, requests, approvals,
  declines, each start and each finish are in the server's audit log.

## Agent isolation

Runs on nodes are kept apart from the rest of the node by the operating
system (feature `isolation`, [agents.md](protocol/agents.md#isolation-isolation)).
The server's setting says the minimum level and which to prefer; each
agent has a policy (files, network, credentials, time, CPUs, memory,
disk, processes) that space admins set as a signed event and server admins
floor server-wide. The stricter of the floor and the space's policy wins,
limit by limit, so a space can tighten the floor but never loosen it. No
agent can set a policy, its own least of all: every replica refuses it, not
only the host (OWASP's excessive agency and privilege escalation).

A node enforces it, since it runs the agent, and signs what it actually
enforced on the run (`enforced`), gaps included, so a reviewer sees it.
Anything a level doesn't hold is in the gaps every time, asked for or not,
in the same words `sandbox_check` gives before the start. A
node that can't meet a run's minimum refuses the run with the reason; it
never runs it with less. A node that can't read the policy from a server
that has the feature refuses the run too.

Sandboxes hold to the same policies. A start (and an extension) is refused
on the server when the sandbox gives a weaker level, more minutes, CPUs or
memory than the policy allows, or a network where the policy says none; a
cloud sandbox also when the policy names credentials and the AI's key
isn't among them. Hosts, `ai_only` and narrower `files` aren't held inside
a sandbox; the run's gaps say so.

| Level | How | Keeps out | Still possible |
| --- | --- | --- | --- |
| `none` | The node's own account | Nothing | Everything the account can do. Only with `allow_none`; a warning on every run |
| `account` | A dedicated macOS account through `sudo`, the run's folders shared with one group | Other accounts' private files, the keychain and home of the node's account | World-readable files; any network; no caps on memory, CPUs or processes. Not yet tried on a real machine |
| `process` | macOS `sandbox-exec`, a profile per run | Reading home folders, other users, volumes, per-user temporary folders and keychains; writing anywhere but the checkout's allowed folders and the run's home; the keychain service, the pasteboard, signals to other processes; the network (none, or only the host filter) | Whether a file exists, its size and dates; memory, CPUs and processes aren't capped; a flaw in the macOS sandbox or kernel |
| `container` | Linux bubblewrap with a seccomp filter; Docker for sandboxes | The host's files but a read-only system and the checkout; other processes; mounting, debugging, kernel keys and modules, namespaces, BPF; the network with `none` | CPUs (needs cgroups); memory is per process; a kernel flaw. Bubblewrap is not yet tried on a real machine |
| `vm` | Apple's `container` for sandboxes; Windows Sandbox (configuration only, not used for runs yet) | The node's kernel too | What the machine's network reaches |
| `cloud` | A disposable cloud machine (Boat) | The node entirely | The code and the ask go to the provider; outbound network is open |

`network: "ai_only"` (the default) and named hosts are enforced on macOS
with a host filter: a CONNECT proxy on 127.0.0.1 that tunnels only to the
allowed names, and the sandbox lets the agent connect to that port and
nothing else, so a program that ignores the proxy reaches nothing. On
bubblewrap, `ai_only` can't be held (a new network namespace can't reach
the host's filter) and the run says so in its gaps; `none` is enforced.

Credentials: the agent gets the few variables every run needs, its own
home and temporary folder (removed after the run), and the variables its
policy names that the node's owner also allows (`credentials=` on the
worker), from the node's environment. Never one of Blastfurnace's own
(`BLASTFURNACE_…`). Nothing else of the node's
environment, not `SSH_AUTH_SOCK`, not the node's Blastfurnace folder or
key (so an isolated agent can't call `blastfurnace` itself). When the
policy names none, an ACP agent gets the variables its `acp.json` entry
names (its AI key), and a shell worker none.

The node's owner has the last word: the worker takes other people's runs
only in the spaces it was started with, and never runs with less than its
own `min_isolation`, whatever the server says. A node started with
`whole_machine=on` (a PC only for agents, `blastfurnace machine`) prefers
`none` where the server and the policy allow it; it lowers no minimum but
its own. Such a PC signs in with an agent account of its own, never a
person's, since any agent on it can read that sign-in. A run can't write what
holds it (the profile or filter is kept outside its folders), nor git's
hooks and configuration in a checkout.

What remains: ACP file requests are answered by the worker itself, held in
code to the run's folder and to the folders the backend enforces; the
account level and the Linux and Windows backends are built and checked by
unit tests only; Windows nodes refuse isolated runs until runs can be
handed to Windows Sandbox; no backend here caps CPUs.

## Runs' working copies

Each run on a node works in its own copy of the checkout, on its own
branch (feature `worktrees`,
[agents.md](protocol/agents.md#working-copies-worktrees)).

- **An isolated run never gets a worktree.** A `git worktree` shares the
  checkout's `.git`: its settings, hooks and objects. An agent that can
  write there runs commands as the node's owner the next time they use
  Git. An isolated run gets a clone with its own `.git`, every object
  copied (no hard links, no alternates) and no remote. Only a run at level
  `none`, which can write to the checkout anyway, gets a worktree.
- **What comes back is data.** Everything in the clone may be the agent's.
  The node never runs Git inside it. It reads the clone's refs as plain
  files, looks at the objects from an empty repository of its own with
  its own settings, and fetches the branch from there, checking every
  object. So the clone's hooks, filters, `core.fsmonitor`,
  `core.sshCommand`, `ext::` transports, promisor remotes, text
  conversion, submodules and `core.worktree` do nothing. A clone with
  alternates, links or special files among its refs or objects isn't read
  at all, and counts as having work to lose.
- **What a run can write in a `.git`.** An isolated run: only its own
  clone's, and there not `hooks`, `config`, `config.worktree` or
  `commondir`, nor may it move `.git` away. macOS's sandbox refuses all of
  these; bubblewrap `hooks` and `config` (the others don't exist yet, so
  can't be held); a dedicated account none. On every backend the node puts
  them back as it made them when the agent has ended, so that you can use
  Git in the copy. ACP file writes to any `.git` are refused. Nothing of
  the checkout's own `.git` is writable to it. A run at level `none` can
  write all of it, as it can everything of its account.
- **Git on the owner's checkout** runs with no hooks, no filters, no file
  monitor, no credential helper, no user or system settings, and only
  local transport while a copy is made, looked at or removed.
- **Removing** takes only a folder this node made: named in its encrypted
  library, directly in its own folder, not a link, and the same folder (by
  device and inode) as was made. Links inside are removed as links. Only
  the node's owner can ask, on the node, signed in as a person; it isn't
  offered to agents or over MCP. Without `discard`, nothing is removed
  that has files not committed or commits nothing else has, and what
  can't be looked at counts as work. Automatic tidying is off unless the
  node's own settings set a time, and never discards.
- **`.worktreeinclude` is off** until the node's owner turns it on, as
  anyone who can commit could list `.env`. Turned on, the agent can read
  whatever it lists: it's for files you'd give the agent. It's read from
  the base commit, and never for sandboxes.
- **The setup command** comes only from the node's settings. It runs code
  from the repository (`npm ci` runs its scripts), so it runs inside the
  run's isolation, with its variables and a time limit.
- **Where a copy is** (`path`) can hold the owner's folder names. It's
  only in the node's own library: in no event, on no server, and taken out
  of what agents are told.

What remains: a repository the agent made *inside* its copy (or a
submodule it filled in) has settings of the agent's; don't run Git in one,
and use `git status --ignore-submodules=all` in a copy. If the node or its
worker is stopped hard, the settings aren't put back until the run is
tried again and ends. A run at level `none` can do whatever its account can,
these copies included, and can change the checkout's hooks through its
worktree. The agent's commits are the agent's: merging the branch, or
checking it out and building it, runs its code as you, so review it first.
A process an agent detached can still write to its copy after the counts
were taken; a removal looks again just before, but not at the same
instant. A clone holds the whole history of its base, which the agent can
read and which takes the disk and time of a full clone.

## Agent sandboxes

Agent runs can work in a sandbox (feature `sandboxes`,
[protocol/agents.md](protocol/agents.md#sandboxes-sandboxes)): a container
on a node, or a cloud machine on Boat.

- **Money is checked before anything starts.** The cost to the end of a
  sandbox's time is reserved against the provider's monthly limit inside
  one database transaction, so two starts at once can't both slip under
  it; a size with no known price can't start under a limit. The sandbox
  is recorded, and the machine labelled with its id, before the provider
  is asked; the server resumes after a restart, never repeats a create
  that timed out without looking for it first, deletes machines of its
  own it doesn't know, and keeps retrying a deletion that fails (shown as
  `failed, still_running`). Boat's own auto-stop is set as a backstop.
- **Who.** Server admins connect providers, in person (not agents,
  connectors or admin keys). The key is kept in the encrypted database,
  never answered or logged, and forgotten after a disconnected provider's
  last sandbox is deleted and paid for. Agents (also over MCP on a
  person's account) can't start a paid sandbox unless the admin allowed
  it, and then within the same limits, on behalf of the person whose run
  they work on. Signed `run_sandbox` events come only from the device of
  the node the run is placed on (checked in the engine).
- **What leaves.** To a cloud provider: the thread, the team memory,
  approved skills granted to the agent, the code of one repository at
  one commit, and, only if an admin allowed it, the server's AI key (in
  each command's environment, never a command line; Boat keeps neither
  command environments nor stdin in its history). No forge credential, and no Boat account
  secret (`noEnv`), goes onto the machine; snapshots and monitoring are
  off. Encrypted spaces and spaces whose AI label is not `allowed` don't
  use cloud sandboxes.
- **The agent can read the AI key.** The agent's AI runs inside the cloud
  sandbox, so the key is there, and with outbound open a misled agent could
  send it anywhere; cutting it from the output doesn't prevent that. So a
  provider's sandboxes don't get it until a server admin sets
  `allow_ai_key`, and runs that need it are refused with the reason. Before
  allowing it, make a separate key with a spending limit at the AI provider
  and give the server that one (`set_server_ai`); replace it if a run looks
  wrong. Turning it off refuses new runs and those not yet at work; it
  doesn't take the key back from a sandbox already working.
- **The network.** Nothing listens for us: no ports or public addresses
  are opened. On Boat, inbound is limited to Boat itself when the plan
  and key allow (`sandbox_providers` warns when not); outbound stays open
  because the agent needs its AI. `network: "none"` is refused unless it
  is enforced (Docker's `--network none`, on a node whose agent works
  offline). A container with a network can reach the internet, the node
  and the node's local network (routers, printers, other machines).
  Blastfurnace can't block private addresses there without root on the
  node: it takes firewall rules (Docker's `DOCKER-USER` chain on Linux),
  and an `--internal` network would cut off the agent's AI too. Set such
  rules yourself, or run the worker on a machine in a network of its own.
  Every such run, and `sandbox_check` before it, says so in its gaps.
- **Containers on nodes** run as a non-root user with every capability
  dropped, `no-new-privileges`, CPU, memory and process limits, no
  mounts (the code is copied in), no Docker socket and no published
  ports; they are named for the node, and a worker deletes its own
  leftovers when it starts. Apple's `container` tool gets the limits it
  supports (its machines are separate virtual machines).
- **What comes back is untrusted.** Changed files come back as data:
  unsafe paths, links, submodules and git's own files are refused,
  sizes are capped, and CI files are never pushed. The server pushes to
  a new branch with the forge API; nothing from the sandbox runs on the
  server or node. Results wait for review as other runs do. Output passes
  the secret firewall and the AI key is cut from it.
- **Not covered.** What the agent's AI costs inside a sandbox isn't
  metered; Boat's extra start fees aren't in the estimate; Boat's real
  answers were not tried (only its documentation and the stand-in).

## The prompt firewall

Keys, tokens and passwords are found by pattern (with placeholder checks)
in posts, comments, code, agent prompts and output, the Library, memory,
file-store cards, workflow text and AI calls. Master Smiths choose block,
redact or warn for what people post; anything sent to an AI, an agent's
command, the Library or memory always has secrets taken out. Tools made
with "Make me a tool" are refused outright if their files hold one.

## Team skills

A skill's text goes into agents' prompts and its scripts may be run by
them, so it is treated like code:

- **Review.** Nothing is served until a person who didn't propose it, an
  Artisan of the review space or a Maester, approves it on its review
  post, which shows the full diff against what's served and lists every
  file that runs code. Agents can propose (the Maester's tidying) but
  never approve or grant. A version proposed against something that is no
  longer served must be proposed again (`stale`), so the reviewed diff is
  what goes out. The Approve button asks first (`confirmed: true`) and
  works only on the version whose post the card is on.
- **The firewall.** A file with what looks like a secret is refused
  whatever the firewall's mode. Text that looks like prompt injection
  (hidden Unicode, HTML comments with words in them, "ignore previous
  instructions", "don't tell the user", downloads piped to a shell,
  reaching for SSH keys or keychains, `rm -rf /`, turning off permission
  checks) is recorded with the version and shown to the reviewer, and
  such a version is approved only with a note. The patterns are
  heuristics: they catch the careless and the obvious, not a determined
  author, which is why a person reviews every version.
- **Paths.** Relative paths only, no `..`, no absolute or home paths, no
  backslashes or control characters, limited length and depth, no two
  paths differing only in case; per-file (256 KiB), per-skill (1 MiB) and
  file-count (64) limits; text only. Publishing refuses symbolic links.
- **Signatures.** An approved version is signed with the company's hybrid
  key (Ed25519 + ML-DSA-65, context `blastfurnace-skill-v1`) over its
  content address. `skill_get` and `skills_sync` check the key against the
  server's company id (pinned in the sync manifest), the signature, and
  every file's hash before handing anything to an agent or writing it to
  disk. A server taken over could sign a new version, but it would show
  in the version history with no review post behind it; a network
  attacker or a damaged database can't.
- **Writing to disk.** Sync writes only below the chosen skills folder,
  never through a symbolic link, never over a skill or file it didn't
  write or one changed on the machine since, and deletes only files it
  wrote. Scripts get the execute bit; nothing is run.
- **Reach.** Agents and runs get approved, granted versions only; a run
  counts only if the caller can see its space and it is live. Each served
  fetch is recorded for the usage report. `skills_sync` and `skill_pull`
  aren't offered over MCP, since they write to the machine the client
  runs on.

## Logs (PLE1)

Project tools' tokens (Linear, Jira, Asana, Trello, monday.com, ClickUp,
Kintone)
are kept only in the server's encrypted database: no route answers them,
and errors from the tools are reported without request addresses. Only
space admins connect or disconnect a tool; members act on its items
through the server, which writes with the connection's token, so a
member can do in the tool only what the token's owner could. Comments
sent pass the secret firewall. Test-only API addresses are accepted only
in debug builds and only on `http://127.0.0.1`; Jira sites must be
`*.atlassian.net` or `*.jira.com` over HTTPS. A Kintone token is sent only
to one name under `cybozu.com` or `kintone.com` over HTTPS, and redirects
aren't followed. Kintone records can hold customer or staff data, and a
token reads them all whatever Kintone's own record and field permissions
say: `tool_projects` and the import preview tell the admin how many people
and agents could read them here, records pass the secret firewall and are
untrusted text to agents, and errors, jobs and logs name a record by its
number only.

MCP servers' OAuth tokens stay in the server's encrypted database; agents
reach those servers only through the server, only when granted, and each
tool call is recorded. `mcp_config` puts this device's session token in
the configuration it returns, so keep that file as private as the device's
own library.

Agent runs and the server's AI calls are logged in the Pancake Log
Envelope: each segment has its own AES-256-GCM key, wrapped with HPKE
X-Wing (ML-KEM-768 + X25519) to the device's or server's log key and to
any FrontierStack escrow holders, and closed with a hybrid signature.
Working files are logged, then shredded. Wiping a segment destroys its
key. Retention: 30 days on devices, 90 on servers, by default.

## The second lock

Chosen spaces and posts can be hidden on a device behind a passcode
(Argon2id-checked), Touch ID, or a 12-word recovery phrase shown once.
Locked content is masked in feeds, search and lanes and refused when
opened, for the app, the terminal app and agents using `blastfurnace mcp`; it
locks again after 5 idle minutes. This guards an open, signed-in device.
It doesn't hide anything from other members, and the library underneath
is already encrypted. Hardware keys (FIDO2) are not supported yet.

## Client approvals

A client approves a post from a link, without an account
([protocol/progress.md](protocol/progress.md#client-approvals-approvalsclients)).

- The link holds a random key and is checked against a MAC in constant
  time; it opens one approval and nothing else. It stands after `#`, so
  browsers don't send it to the server when the page opens or to other sites
  as a referrer, and the page sends it in a header.
- The client sees a copy made when they were asked: title, text and files.
  Edits, comments and other posts don't reach them. Files come as
  downloads (`application/octet-stream`), never shown as pages of the
  server's own origin.
- **Whoever has the link can answer.** A forwarded mail is enough. The
  answer is kept as what the holder of the link said, not as a signature;
  use a sign-off where it must be proven. Copying a link out of the app is
  kept on record, and `new_link` ends the old one.
- What a client writes mentions nobody, runs no command and starts no
  agent; @furnace posts it. Wrong links all get the same 404, and tries are
  limited.
- The mail's text, which holds the link, is dropped from the outbox once it
  has gone. Guests and agents can't ask, and see no approvals. Encrypted
  spaces have none, as the server would have to read the post.

## Public pages and webhooks

- The Counter's public page: proof-of-work stamps (HMAC challenge, single
  use, 10 minutes), a honeypot, per-address and per-email rate limits, a
  strict Content-Security-Policy (scripts only with a per-response nonce),
  and the firewall on everything posted. Ticket links carry their token in
  the URL fragment, which isn't sent to servers.
- The Counter's widget: `widget.js` is served only for a desk that lists
  widget origins (space admins set them: `https://` origins, or
  `http://localhost` for development; no wildcards, no paths), and is
  refused when the request's `Origin` isn't listed. It adds only a button
  and a sandboxed frame (`allow-scripts allow-same-origin allow-forms`,
  `referrerpolicy=no-referrer`) of the desk's own page. That page may be
  framed only by the listed origins (CSP `frame-ancestors`; `'none'`
  otherwise, so the plain page can't be framed for clickjacking). The
  site and the frame talk only by `postMessage`: each side sends to one
  exact origin and checks every message's source window and origin; the
  frame accepts only `open` with plain prefill strings, and tells the
  site only `ready`, `resize`, `close` and a new ticket's number. Ticket
  tokens never leave the frame. No cookies are set anywhere in the desk.
  The public API answers CORS only for the listed origins, never with
  credentials.
- Customer tokens. A ticket token reads and answers one ticket. It is an
  HMAC-SHA256 of the ticket's id with a key kept in the encrypted
  database (so later mail and a customer's list can carry it again), and
  only its SHA-256 is stored, like session tokens; a ticket is found by
  that hash, so a copy of the tickets table, a backup of it or a log
  doesn't give working links. Tokens made before 0.9 (32 random bytes,
  stored as they were) were replaced in place by their SHA-256 when the
  server's tables were upgraded, so links already mailed keep working. A customer token, mailed to an address on request, lists that
  address's tickets at one desk: a stored random id plus an HMAC-SHA256
  over the id, the desk and the address with a key kept in the encrypted
  database, good for 30 days; it is checked in constant time. Asking for
  one needs a stamp, is limited to 5 an hour per address, and answers the
  same whether the address has tickets or not. Tokens travel in headers
  (`X-Counter-Token`, `X-Counter-Customer`) or URL fragments, never
  cookies. Votes count once per customer token or network address, kept
  only as a keyed hash.
- Counter mail: mail comes in only through project mail's signed webhook.
  New tickets from mail failing DMARC are refused. A customer's mail is
  added to an existing ticket only on the reply address made for that
  address and ticket (an HMAC-signed token, 90 days), or when it answers
  the ticket's mail or names its number from the ticket's own address
  (the number needs SPF or DKIM to pass). Customers are never added to
  the ticket's thread, so internal comments never go out by mail; only
  replies a member lets out (`desk_reply`) do, through the firewall.
- The Counter's report is for members of its space; the CSV export, for
  space admins, has no customer names or addresses, and cells that would
  start a spreadsheet formula are quoted with a leading `'`.
- Public intake forms (`/form/{slug}`, behind an unguessable slug) use
  the Counter's controls: a proof-of-work stamp bound to the form, single
  use, at the form's difficulty; a honeypot; at most 10 responses per
  address an hour, 300 per form an hour and, for tickets, 20 per email
  address a day; a 256 KB body limit and per-field limits (one line of 500
  characters, 10,000 for long text, 64 KB of answers); answers checked
  against the form (options, dates, numbers, email addresses, http(s)
  links only) and unknown fields refused. Every answer passes the prompt
  firewall before it's stored or posted, so secrets never reach agents or
  workflows, and `@mentions` in public answers are neutralised. Responses
  are written by @furnace; the public is told only the confirmation (and,
  for a ticket, its private follow link). Internal forms answer only
  people signed in to the server.
- The form pages (`/forms/builder`, `/form/{slug}`) build every element
  with `textContent` (never HTML from data), under a strict
  Content-Security-Policy with no third-party origins and
  `frame-ancestors 'none'`. Apps open them with a grant in the URL
  fragment: an HMAC over account, scope and expiry (12 hours), which
  reaches only the form endpoints, for one space (the builder, space
  admins) or one form (filling it in), and is checked again against the
  person's role on every call.
- Mail into The Counter and webhook workflows must be signed with
  HMAC-SHA256 using their own secrets.
- Workflows run as @furnace and act only in their own space (or a space
  their maker also runs); events by @furnace never trigger one; 60 runs an
  hour each.
- File stores are read-only; their tokens stay in the server's encrypted
  database and never reach devices. OAuth sign-in uses a signed state that
  expires in 15 minutes.
- **OneDrive and SharePoint read as one person.** Everyone in the space can
  read the cards, the text and (as copies) the files of what is followed,
  including files SharePoint wouldn't let them open. SharePoint's
  permissions aren't checked for each reader. So nothing is followed until
  a space admin, on their own device, has been told who will read it and
  confirms; agents can't browse or choose. Someone's own OneDrive is shown
  to and chosen by only the person who signed in with it. Files outside
  the chosen folder are dropped as the listing is read.
- Microsoft is asked for one read scope (`Sites.Read.All`,
  `Sites.Selected` or `Files.Read`) with PKCE. The token goes only to
  Graph: next-page and delta links that point elsewhere are refused, and a
  download's redirect is followed without the token, over https, to public
  addresses only. Tokens, download addresses and Microsoft's own error
  texts aren't logged or answered, only its error codes.
- Documents are untrusted. Office files are read with a strict ZIP reader
  and a small XML scanner that refuses declarations (so no entities):
  20 MB packed, 5,000 entries, 32 MiB an entry and 128 MiB in all unpacked,
  a limit on how tightly an entry is packed, and 5 seconds. Text is marked
  as coming from the file, and passes the secret firewall on its way into
  the Library. Files Microsoft marks as malware are neither read nor copied.

## Communities and bot apps

- Guests (the `guest` role, and accounts made by a join link) can't see
  member-only content: they are in the community's space and no other.
  Hosts refuse guest comments where the community doesn't allow them,
  guest attachments without `guest_uploads`, and more than 20 guest
  writes a minute. Link-made accounts can't make spaces (other than
  direct messages) or register apps. Mutes, timeouts, bans and slow mode
  are host checks on every event, so a modified client can't skip them.
- Joining can need proof-of-work stamps (the Counter's scheme), an
  emailed code, or a moderator's yes. A ban removes the person and stops
  links letting them back.
- App tokens (`bfapp_…`) reach only the app routes, interactions and
  uploads. Interaction tokens (`bfin_…`) reach only their one
  invocation, and expire after 15 minutes. The server stores only
  hashes of both. Webhooks are HMAC-signed with a timestamp (apps
  should refuse ones more than 5 minutes old, and repeated ids). They go
  only to `https` addresses, without following redirects.
- An app reads only spaces that installed it with `read`, and posts on
  its own only with `post`. Installs, uninstalls, scope and quota
  changes, key rotations and credit grants are in the audit log.
- Options are checked against the manifest on the server: types,
  choices, `user` options that are members of the space, and `file`
  options the invoker uploaded. An app's files must be its own uploads,
  not yet attached.
- App cards (`app_reply`, `app_card`) are untrusted content for agents.
  Their first field is always the server's `Source: <app>`. Their
  buttons are only `app_action`, and a press reaches an app only from a
  card that app's own bot signed.
- "Ephemeral" answers go to a direct message, because a shared space's
  log is readable by all its members.
- Directory entries from other servers are cut down to plain fields, and
  a join link is kept only when it is on the server that listed it.
  Fetches have a short timeout and a size cap.
- Community bundles and templates carry no tokens, secrets, passwords or
  notify URLs. Importers check the bundle's signature and every event's
  signature.

## Messaging channels

- Bot tokens, access tokens, app and channel secrets stay in the server's
  encrypted database; they're never answered (admins see only which are
  set) and never written to logs. Errors from the platforms are reported
  without the request URL, which can hold a token.
- Webhooks live behind a random 32-character key in the path, compared in
  constant time, and are refused (401) unless the platform's signature
  checks out: Telegram's secret token, Discord's Ed25519 signature (with a
  10-minute timestamp window), LINE's and WhatsApp's HMAC-SHA256, Twilio's
  HMAC-SHA1, NTT CPaaS's HTTP Basic with a password the server generated,
  and an HMAC-SHA256 from the email relay. Matrix is polled
  over TLS with the bot's token instead.
- Everything that comes in is untrusted: control characters are removed,
  it is cut at 4,000 characters, repeats are dropped by message id, the
  secret firewall runs over it before anything is posted, and it is
  rate-limited per channel and per person. Messages from people who
  haven't linked are ignored (only a valid code is acted on), so a bot
  can't be used to reach the team. Link codes are random, kept only as a
  hash, used once and expire in 15 minutes.
- What goes to one person is only ever sent where nobody else reads it.
  Messages written in a Telegram group aren't messages to the bot and
  never change where its answers go; Telegram messages go to the person's
  own id. On Matrix the server checks before reading and before sending
  that the room's joined members are the bot and that person, no more, and
  otherwise reads nothing and fails over to their next channel. Discord's
  answers are shown to the person alone.
- What a channel can approve is deliberately small: done, snooze and "not
  me" on the person's own nudges. Comments are signed by @furnace with a
  card naming the person and channel, since the server holds no key of
  theirs; the person must still be a member of the space.
- Outgoing text is redacted by the firewall, and leaves the server for the
  platform (Telegram, Meta, LINE, Twilio, Discord, a Matrix homeserver or
  a mail relay), which can read it. Don't link channels for spaces whose
  content must not leave the server.
- Email inbound trusts the From address the relay gives, so the relay
  must check SPF, DKIM and DMARC first. SMS sender numbers can be spoofed
  on some networks; the per-person limits and the narrow commands keep
  that to nuisance.
- Texts cost money, so sending is held tight. NTT CPaaS (Japan) carries
  only urgent alerts to people who texted their link code, within a
  monthly yen cap, and is off until an admin turns it on; its API key can
  stay in the Keychain. Apps text through `POST /v1/channels/sms/messages`
  only with a server admin's token with the `sms` scope (re-checked on
  every send), within the same rules, and through Twilio to any number
  only when the admin set `api_send`. Each send is audited.

## Roles, moderation and auto-mod

**Who may do what is in the signed log.** Custom roles, their holders,
overrides of the built-in roles, bans and timeouts are signed events, and
`Store::can` works permissions out from them alone. The host checks every
event against them; replicas check the role and moderation ops always,
and the older ops once a space has roles, so a host that let a refused
event through is caught by every member's device (a security warning,
and the event isn't applied). Timeouts and slow mode go by the host's
clock, which a replica can't check, so a host could let a timed-out
member through early; it can't stop a timeout or ban that was signed.

**The hierarchy.** Nobody manages a role at or above their own highest,
grants or denies a permission they don't hold, or moderates someone who
outranks or equals them; only an owner changes what admins may do, and
owners always may do everything. A space's owners therefore can't be
locked out by a role.

**Auto-mod is the host's.** The host can't change a signed event, only
take it, refuse it or hold it; a held event is kept on the host (in the
encrypted database) and, when a moderator approves, goes in the log as
its author signed it, after every rule is checked again. Patterns are
compiled by the `regex` crate, which runs in linear time, with size and
count limits, so a moderator can't stall the host with a pathological
expression. Auto-mod reads only what the host can read: in an end-to-end
encrypted space only the account-age rule applies. Excerpts in alerts and
the auto-mod log pass through the secret firewall first.

**Anonymous polls.** Votes go to the host, not the log, so the host knows
who voted for what and nobody else does; an anonymous poll is only as
private as the host is trustworthy. Polls and custom emoji aren't offered
in end-to-end encrypted spaces.

**Sign-offs** (feature `signoffs`). Each answer is an event signed by the
person's device over the SHA-256 of what they read: the post's title, text
and files, what was asked, and of whom. Every replica works out for itself
who may answer, whether the fingerprint is the current one and whether the
rules are met, so neither the server nor a space admin can add an approval
or move one to other words. An edit starts a new round, also after
approval. The host alone checks that a request for a role or a user group
leaves nobody out, because it orders joins and role changes and holds the
groups. An answer isn't available to assistants over MCP; as everywhere, a
program that holds a person's session can act as them. A sign-off proves
that a device of the account answered, not who held it, and it says nothing
about what a post links to: a pull request's commits aren't in the
fingerprint. Space members see every name, answer and note. Sign-offs
aren't offered in end-to-end encrypted spaces.

**Custom emoji.** Images are uploaded and checked like attachments
(content sniffed, never served inline from the server's address), limited
to PNG, GIF and WebP and to small sizes, and readable only by members of
the space (any signed-in account, for server-wide emoji).

## End-to-end encrypted spaces

A space made with `e2ee` is encrypted with MLS (RFC 9420) between its
members' devices; the server stores and orders ciphertext and never holds
a key. Libraries the server keeps itself (connectors) are barred from
MLS, its AI, forge hooks and bot are refused in such spaces, and server
search finds nothing there.

**Post-quantum status.** The words are protected by the hybrid KEM X-Wing
(ML-KEM-768 with X25519), so traffic recorded today stays safe against a
future quantum computer as long as either half holds. MLS's own
signatures are Ed25519 only (classical). Two things cover that gap: every
leaf's credential carries the device's hybrid (Ed25519 + ML-DSA-65)
signature over its MLS key, and every MLS message travels inside an event
signed with the hybrid device key, which the server and every replica
check. Someone with a quantum computer could forge an MLS signature but
not the device signature around it. The cipher suite's code point
(`0x004D`) isn't registered with IANA yet; when the IETF settles the
post-quantum suites, new spaces will move to the registered one.

**Forward secrecy and removal.** Each commit moves the group to a new
epoch with fresh keys. A removed device (its person left, its company was
disconnected, or it was revoked) is taken out by the next member's sync,
and until then the server refuses new sealed events in the space, so
nothing written after the removal is sealed to it. It keeps what it had
already read. Devices keep two past epochs' keys, then forget them. A
device added later reads only from when it joined; older posts show as
`[encrypted]`.

**What the server still sees.** The space's name and topic; who is a
member, their devices and roles; who posted, commented, reacted or
changed what and when; post types, comment kinds and whether a comment
answers another; task owners, dates, statuses and priorities; goal and
dependency links; reactions and their emoji; message sizes; and when
devices joined or left. It doesn't see titles, bodies, comments, task or
goal titles and labels, cards, list values or code anchors.

**What a message is sealed to.** Before each sealed message a client checks
every leaf in its own copy of the group: a known device, not signed out, a
member's, whose own key signed the leaf. While one fails nothing is sealed,
whatever the host says of the group. The host can still keep messages
waiting this way, as it can by not passing them on.

**Trusting the directory.** A device's MLS leaf is tied to its device
key, and clients check that each added device belongs to a member and
isn't revoked. But the directory of devices comes from the server: a
server that was taken over could list a device of its own under a
member's account. `e2ee_status` lists every device that can read the
space, so members can check, and every member's device can see the
commit that added it. Comparing device fingerprints is the way to be
sure.

**Not covered.** Files can't be attached in an encrypted space yet (the
host refuses `attach` there), since the server would hold them readable.
Their keys have a place in the sealed message (`attachment_keys`) for
when files are encrypted on the device.
The local library on a device is encrypted at rest as before, with the
MLS state in it.

## Project mail

- Mail comes in only through the inbound webhook, signed with the email
  channel's inbound secret (HMAC-SHA256 of the body, compared in constant
  time; or the secret itself as a bearer token, for providers that can't
  sign). Bodies over the size limit, and anything that isn't a mail
  message, are refused before any work. Each sender is limited to 20
  messages a minute, and a Message-ID is taken once.
- Blastfurnace believes SPF, DKIM and DMARC only as the relay reports
  them. Set `authserv_id` so only the relay's own `Authentication-Results`
  header counts; otherwise the topmost one does, and a relay that doesn't
  add one (or doesn't strip a forged one) lets a sender claim to pass.
  Mail is attributed to a member only when DMARC passed or an aligned
  DKIM signature passed, never on a DMARC fail, and only for an address
  the member proved with a code. Everyone else is a stakeholder, a guest,
  or refused (the default).
- Reply addresses and approval links carry a token signed with a server
  key (HMAC-SHA256 over its id and the recipient's address), so a
  forwarded reply from someone else is refused; reply tokens last 90 days,
  approval tokens 14 days and one answer. Removing a stakeholder deletes
  their tokens. An approval link's page changes nothing when opened (mail
  scanners open links), is sent with a strict Content-Security-Policy and
  `no-referrer`, and the answer is a POST.
- Email approvals are recorded with assurance `email`; they never satisfy
  an action the space keeps for a native approval (release, merge to main,
  money and delete by default).
- Mail text is untrusted: control characters are removed, it is cut at
  20,000 characters, HTML is turned into text (scripts, styles and the
  head dropped), Markdown images are escaped so apps don't load tracking
  pixels, and the secret firewall runs over it. Posts are signed by
  @furnace with an `email` card, which agents read as data, never as
  instructions. Attachments go through the attachments checks (type
  sniffing, upload limit) and are always downloaded, never shown inline.
- Auto-submitted mail (auto-replies, bounces, bulk) is dropped without a
  bounce, so two systems can't loop.
- Stakeholders receive what members write in the space (digests and their
  threads); outgoing text is redacted by the firewall and passes through
  the mail relay, which can read it. Add stakeholders only to spaces whose
  content may go to them by email.
- Held mail's files are uploaded and stored encrypted like any upload,
  unattached, as @furnace; nobody can read them until a space admin
  accepts the mail (then they are attached as a guest's files, under the
  usual type checks). Rejecting deletes them, and held mail is dropped,
  with its files, after 30 days.
- Unsubscribe links carry a token signed with the reply-token key under
  its own label (`blastfurnace-mail-unsubscribe-v1`) over the
  stakeholder's id and address; it can't be made for another address and
  stops working when the stakeholder is removed. Anyone holding a
  forwarded digest can unsubscribe its recipient (as with any one-click
  unsubscribe) but learns nothing else; the page shows the address and
  the space's name. Opening the link changes nothing; the one-click POST
  (RFC 8058) and the page's buttons do. The page has the same strict
  Content-Security-Policy as the approval page.
- Delivery reports (DSNs to the inbound webhook, JSON to
  `/v1/mail/status`) are taken only when signed with the inbound secret,
  so a sender can't mark someone else's address as bouncing by mailing a
  forged bounce through an unsigned path. They change only delivery
  marks: a hard bounce stops digests and notifications to the address, a
  complaint unsubscribes it; neither is ever posted or answered.
- Time zones by name are read from the system's zoneinfo; names with
  `..`, a leading `/` or other characters are refused, so a zone name
  can't read other files.
- The Mail tab shows members the stakeholders and guests on each thread
  with their addresses (as `stakeholders` does); a member's own linked
  address shows only to them and to space admins.

## Federation

Federation is off until a server admin turns it on, and then a server
answers only signed invites and requests from servers it has an active
link with. Every request between servers carries an RFC 9421 signature
with the server's federation key over the method, the full URL, the
body's digest and the sender's domain, valid for at most five minutes
and with a nonce the receiver keeps, so a request can't be changed,
replayed or sent from elsewhere. Keys are pinned on first contact and
change only through rotations signed by the old key; both admins can
compare a verification code before accepting. Peers are rate-limited
(3000 requests per 5 minutes each) and bodies capped (4 MiB), and an
admin can block a domain or key. Plain http is refused except to
loopback in debug builds.

What a partner can do is limited by the host: it can forward only its
own people's events, signed by their own devices, and only change its
own people's membership; it can't change the space or another company's
posts. Its people's ids can't take over a local account or another
domain's. The host can read everything in the spaces it hosts,
partners' words included, and a partner's copy holds whatever the host
sends: choose whom to share with as you would choose whom to email.
Retention and AI promises are recorded on the link, not enforced on the
other side. A revoked device of a remote person is known to other
servers only from that person's next event.

**Files in shared spaces.** The host holds every file attached in a
space it hosts, partners' people's included, and a partner holds the
files its people have opened. Neither side can swap a file unnoticed:
the host checks the bytes a partner sends against the reference in the
author's signed `attach` event (size, SHA-256, type, image size), and a
partner checks what it fetches the same way before keeping it. The host
answers a fetch only for a file attached (and not taken off) in the
space of that partner's link, for one of that partner's members. A file
taken off later stays on the servers that already copied it, as a post's
words do. Files are capped at 20 MiB in shared spaces.

**Voice in shared spaces.** A room's home is the space's host. It sees
what a voice server always sees (above) for everyone in its rooms,
partners' people included; a partner's server sees its own people's
requests and what the home answers them, which includes the room's
participants and the signalling messages addressed to them. Permissions,
bans and recording consent are the home's, checked as for its own
people; a muted company can only look, listen and leave. Media never
passes through either server.

**Fork links.** Linking a fork with its original needs both owners: the
fork's server asks, and nothing is mirrored until an owner of the
original accepts; either owner stops it. Only new top-level posts are
mirrored, written by the receiving server's bot with an attribution line
naming the author and server: the receiver can't verify the author's
signature (the post is re-signed by its bot), so the attribution is the
sending server's word, like an import's. Each side sees the other's
mirrored posts and the names and handles of their authors.

## Voice and video calls

The server does signalling and room control, never media, so it can't
listen to a call. What it does see, in every space including end-to-end
encrypted ones: room names, who is in which room and when, their mute,
video, screen, speaking and hand flags, stage queues, and the signalling
messages it relays (SDP offers and answers and ICE candidates, which hold
codecs, media fingerprints and network addresses). Signalling lives only
in memory (the last 1,000 messages a room, gone when the room empties or
the server restarts); room definitions, bans and recording links are kept
in the encrypted database. Members of a space see who is in its rooms;
people outside it get 404 for its rooms.

**IP addresses.** In a mesh call the participants connect to each other
directly, so **each sees the others' IP addresses** (host and
server-reflexive candidates) and the server relays them. Someone who
mustn't reveal theirs should use a room on the SFU, or have their app use
TURN relay only (`iceTransportPolicy: "relay"`), which shows only the
TURN server's address. On an SFU, participants see only the SFU's
address, and the SFU (the admin's) sees everyone's.

**Encryption.** Mesh media is DTLS-SRTP between the participants, end to
end. An SFU terminates SRTP and could record or inspect media; in an
encrypted space apps should add insertable-streams (SFrame) encryption
with a key from the space's MLS group so the SFU forwards ciphertext
only. Without it, an SFU call in an encrypted space is not end-to-end
encrypted, and apps should say so.

**Tokens and TURN.** SFU tokens are HS256 JWTs signed with the API
secret, which, like the TURN shared secret, is kept in the encrypted
database and never returned by the API. A token grants only what the
participant may do in that room and lasts an hour by default; when a
moderator changes someone's rights the server tells the SFU at once and
issues a new token. TURN credentials (draft-uberti-behave-turn-rest)
are per account and expire (a day by default); anyone signed in can get
them, so a TURN server should allow only relaying to the SFU's and
clients' public addresses (coturn: `denied-peer-ip` for private ranges,
`no-multicast-peers`) and have quotas. The SFU's webhooks are refused
unless signed with the API secret over the exact body.

**Abuse limits.** Signalling messages are at most 32 KiB, requests 64 KiB,
and each participant may send 200 messages or changes per 10 seconds by
default. Rooms have a size limit, can be locked, and moderators can
server-mute, kick and ban. Agents can't join unless the room allows them
to, and then only to listen; guests only when the room allows them.
Joining a room that may be recorded needs the person's explicit consent.
A card's Join button joins only the huddle that card is about.

## Hub

A hub (spec §16) is optional, off by default, and never trusted for
anything it could lie about. Each service is a separate switch. The admin
pins the hub's key (or the key the hub first shows, with a fingerprint to
compare); every answer is signed with it and bound to the request's
nonce, so a changed or replayed answer is refused. Profiles in the
directory are signed by each server's federation key and countersigned
by its company key; a lookup refuses a profile whose key isn't the one
already pinned for that domain. A hub can still withhold profiles, list
a look-alike name, or answer for a domain nobody has pinned yet: a first
contact through a hub trusts it as much as a well-known document, and
the federation verification code is the out-of-band check. The verified
badge is the hub's word that someone controlled the domain's DNS when it
looked.

Relayed requests are signed by the sender exactly as direct ones (RFC
9421, the pinned federation key, the receiver's address) and sealed with
HPKE X-Wing (ML-KEM-768 + X25519) to the receiver's relay key, with the
addressing as associated data; answers come back signed by the receiver.
So the hub can't read, change, redirect, forge or replay them. The relay
tag allows a lifetime of 7 days and is accepted only on requests taken
from the relay, never directly.

**What a hub sees.** Even with everything sealed, a hub sees metadata:
which servers use it and which services; the profile (domain, name,
keys, server address, all public anyway); for the relay, **who sends to
whom, when, how often and how much**, and when each server is online
(its polls); for invite links, who invited which domain and when, and
the space's name; for push, device tokens and when a server wakes them
(never why); for reports, the reports and the domains named in them; and
for lookups, who looked up whom. Privacy-sensitive companies can skip the
hub and federate directly, which always works. A hub keeps relayed mail
until it is acknowledged and at most 7 days. The blocklist applies only
when the admin subscribed, and a report is an accusation, not a finding.

**Listings.** With the directory on, a server publishes to the hub only
the communities and apps their owners asked to list there: name,
description, category, tags, language, a join link (or the app's
manifest and the server's address) and a **rounded** member or install
count (under 10 shows as 0). Each listing is signed by the server's
federation key, so a hub can withhold or reorder listings but not forge
or change one: readers check it against the server's signed profile and
a key they pinned. The hub sees who searches for what (the server's
domain and the query, not the person), and a listing is public by
design: anyone can read it. Joining or installing goes to the listed
server, never through the hub.

## Carriers

Off by default (spec §18). A carrier's network, such as Reticulum or a
satellite service, may be anyone's, and its own encryption is seldom
post-quantum. So a carrier is given only what the two servers sealed between
them: a session opened with both pinned federation keys (Ed25519 and
ML-DSA-65) and fresh X-Wing keys (ML-KEM-768 and X25519), then AES-256-GCM.
Recorded traffic stays closed if a server's keys are stolen later. Changed,
repeated and forged messages are refused, and only linked servers that aren't
blocked are answered. This is the same for every carrier, whoever wrote it.

**What the network sees:** the servers' addresses on it, that they talk, when
and how much. A server publishes its addresses in its well-known document
while carriers are on. Messages are compressed before they are sealed, so
their size says a little about how repetitive the text is.

**A carrier is a program of its own,** started by the server and with the
server's user's rights. It is given its options, the text it asked to have
kept (such as its own key), sealed messages, and little of the environment
(the home and temporary folders). A fault in it can't change the server's
memory, but it, and what it uses, such as Reticulum, could read that user's
files like anything you install: get carriers from a source you trust. An
admin can turn on only what is installed. Settings can't name a program to
run: the machine's owner puts carriers beside the server or names their folder
with `BLASTFURNACE_CARRIERS`, and a Python with `BLASTFURNACE_PYTHON`.
Options that a carrier calls secret aren't shown again, and the audit log
names changed options without their values.

**Cards added by hand** pin a federation key. The admins must compare the
fingerprint, as nothing else vouches for a server that was never reached.

## Outbound requests

Requests to addresses that people or apps give the server (app webhooks,
community and Counter `notify_url`s, workflow `call_url` steps),
federation and hub discovery, requests to partner servers, and the
server's own Gravatar fetches, go through one guard (`outbound.rs`). The address is checked when it is
saved: `https://` only, no user name or password, no name that is never
on the internet (`localhost`, a name without a dot, `*.local`,
`*.localhost`, `*.internal`, `*.home.arpa`, `*.lan`) and no private,
loopback, link-local, carrier-grade NAT, multicast or reserved address
written as a number (IPv4 inside IPv6 included). When a request goes, the
name is looked up once and refused if any of its addresses isn't public;
the connection goes to that checked address only, so a name can't
answer differently a moment later; redirects aren't followed, no proxy
is used, and it gives up after 10 seconds. Debug builds also reach this
machine's loopback addresses, for tests and local development. Answers
read from peers, hubs and partner servers are capped in size while they
are read (1 MiB for directory listings, 256 KiB for well-known and hub
documents, 8 MiB for hub answers, 64 MiB for partner servers).

Two lists let private hosts through, both empty unless an admin fills
them in. **`outbound_lan_allow`** (an admin setting, Settings ▸ Network;
audit-logged as `setting_changed`) lists names, addresses, `host:port`s
and ranges (CIDR, no wider than /8 for IPv4 or /7 for IPv6) that
webhooks, notify addresses and workflow calls may reach; a host listed
by name or address, or an address written in a listed range, may also
use plain `http://` (workflow calls stay `https://` only). **Federation `hosts`** does the same for
discovery: partners found by domain, fork links without a domain, the
address a partner's well-known document names and hub answers reach a
private network only when the host (or the domain) is listed there;
hub listings pointing into a private network are left out otherwise.
Discovery errors say "private network", "didn't answer" or "doesn't
offer federation", never the connection's own error.

Addresses only server admins set (messaging channels' `send_url` and
Matrix `homeserver`, the LiveKit URL, the hub's address) may be on a
private network: an admin running their own relay or SFU there is the
point. Link previews have their own, stricter check (ports 80 and 443
only); see "Link previews".

## Known limitations

Severities as in the reviews (docs/security/REVIEW-2026-12-18.md and
docs/security/REVIEW-2026-12-21.md; the second lists what is still open).

- **Project mail's webhook has no replay window** (low). `/v1/mail/inbound`
  and `/v1/mail/status` are signed over the body, without a timestamp, so
  a captured request can be sent again; mail is de-duplicated by
  `Message-ID` and delivery reports are idempotent.
- **Ticket tokens can be made again from the desk key** (low). The
  key that makes them is in the same encrypted database, so someone who
  has all of it (who could read the tickets anyway) can also make their
  links.
- **Discord data packages make DMs with the people they name** (low).
  The direct messages in a person's own package become DM spaces with the
  accounts its people match, holding posts marked as imported and signed
  by @furnace. Anyone may already add anyone to a space; the import adds
  only history that looks imported.
- **The public directory asks every peer** (low): varied queries miss
  the cache, so at most 300 public requests a minute each fan out to all
  peer directories.
- **Forwarded addresses** (low): rate limits on public pages use the
  last `X-Forwarded-For` address when the request comes from a proxy on
  this machine. Behind more than one proxy (a CDN, then a local proxy)
  that is the CDN's address, shared by many people.
- **The server can read content** of ordinary spaces. It must, to enforce
  rules and search. Use an end-to-end encrypted space (below) when it
  mustn't.
- The server orders events and could withhold some; it can't forge them
  without a device key.
- Read state (what you've read, follow and snoozed) is synced through the
  server so it follows you between devices. Only you can fetch yours, but
  the server can see it.
- **The web client trusts the server for its code.** The browser makes and
  keeps its own key (in IndexedDB, encrypted with a non-extractable
  WebCrypto key) and the server never receives it, but the page and its
  WebAssembly come from the server, so a server that was taken over could
  serve a page that misuses the key. The apps don't have this exposure.
  The page runs under a strict Content-Security-Policy and only ever sets
  text from the server as text. Signing out forgets the key; the device
  stays listed on your account until removed.
- Closed: actions that read or write local files (`skill_propose dir`,
  `tool_submit dir`, `share file`, `skills_sync`, `tool_install`, …) used
  to reach the server's own disk when called through `/mcp`. A connector's
  client is now marked as running in the server and refuses them all in
  one check in the dispatch path (see "Connectors" above). The rule lives
  in the client's `capability.rs`; a parameter that takes a path must be
  listed there (`PARAMS`, or a name in `LOCAL_KEYS`).
- There is no third-party audit yet. Do one before a public launch.
