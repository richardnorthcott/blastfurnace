# Security

Report vulnerabilities privately to Enfour, Inc. rather than in an issue.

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
- Cards (structured content with buttons) can be posted by any writer, so
  their buttons may only run a short list of actions that act on the
  card's own post (react, resolve, comment on or close the linked issue,
  and the like), only when pressed, and the app asks before one that
  changes something outside.
- Device private keys are stored only inside the encrypted library and
  are zeroized in memory when dropped. Revoking a device (Settings ▸
  Security) ends its sign-in and the server stops accepting its events.

## At rest

- The server's database and every client library are **SQLCipher**
  (AES-256) with a random 256-bit key. The engine refuses to open an
  unencrypted database.
- The server's key is `BLASTFURNACE_DB_KEY` (hex) or `<data>/db.key`, which
  must be mode 0600 or the server won't start. Back it up: without it
  the data can't be read.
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
- Sessions: random bearer tokens, stored only as SHA-256, 90-day sliding
  expiry. Changing a password signs out every device.
- Registration: the first account becomes the admin; after that only by
  one-time invite (7 days) unless the server runs with
  `--open-registration`.
- Sign-in is rate limited to 20 attempts per address per 5 minutes;
  changing a password counts too, since it checks the old one. Every
  limit answers 429 with `Retry-After`.
- Every account and security change goes into an **audit log** whose
  entries are hash-chained; `blastfurnace-server audit-verify` checks the chain.

## Admin keys

An admin key (`bfadm_…`) is for a supervisor on the server's machine. It
is stored hashed, reaches `/v1/admin/` only (anything else answers 403),
acts as the admin who made it, can't make another key, and stops working
when revoked or when that person is no longer an admin. The program that
writes anchors to a chain runs on the server's machine, so it is only set
there: `PUT /v1/admin/anchor` keeps the existing command.

## Connectors (`/mcp`)

Claude, ChatGPT and other MCP clients sign in with OAuth 2.1: dynamic
registration (https redirect URIs, or localhost), the person's handle and
password on the server's own page (no framing, no-store, rate limited,
failures audited), and PKCE S256. Codes work once and last 5 minutes;
access tokens last an hour, refresh tokens 60 days and turn over on every
use; all are stored hashed.

Each connector becomes a device of the account with its own Ed25519 key,
kept in a per-connector library encrypted with a random key that lives in
the server's encrypted database. It acts only through the MCP tools, so
the person's permissions and the prompt firewall apply. Signed in for one
workspace, it is offered only tools that name a space, post, run or
comment, and anything in another workspace is refused. Signing the device
out ends its tokens at once. The server does hold that device key: a
connector's posts are signed by the server on the person's behalf, which
the device's name makes plain.

## Forge webhooks

Each hook has its own random secret. Deliveries must carry a valid
HMAC-SHA256 signature (Gitea/Forgejo `X-Gitea-Signature`, GitHub
`X-Hub-Signature-256`), compared in constant time. GitLab sends the
secret itself (`X-Gitlab-Token`) rather than a signature, so a GitLab hook
must be reached over HTTPS; the token is compared in constant time. Events created from
webhooks are signed by the server's own agent account (`@furnace`).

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
server admins create spaces in an import.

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

## The prompt firewall

Keys, tokens and passwords are found by pattern (with placeholder checks)
in posts, comments, code, agent prompts and output, the Library, memory,
file-store cards, workflow text and AI calls. Master Smiths choose block,
redact or warn for what people post; anything sent to an AI, an agent's
command, the Library or memory always has secrets taken out. Tools made
with "Make me a tool" are refused outright if their files hold one.

## Logs (PLE1)

Project tools' tokens (Linear, Jira, Asana, Trello, monday.com, ClickUp)
are kept only in the server's encrypted database: no route answers them,
and errors from the tools are reported without request addresses. Only
space admins connect or disconnect a tool; members act on its items
through the server, which writes with the connection's token, so a
member can do in the tool only what the token's owner could. Comments
sent pass the secret firewall. Test-only API addresses are accepted only
in debug builds and only on `http://127.0.0.1`; Jira sites must be
`*.atlassian.net` or `*.jira.com` over HTTPS.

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

## Public pages and webhooks

- The Counter's public page: proof-of-work stamps (HMAC challenge, single
  use, 10 minutes), a honeypot, per-address and per-email rate limits, a
  strict Content-Security-Policy, and the firewall on everything posted.
  Ticket links carry their token in the URL fragment, which isn't sent to
  servers.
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

## Messaging channels

- Bot tokens, access tokens, app and channel secrets stay in the server's
  encrypted database; they're never answered (admins see only which are
  set) and never written to logs. Errors from the platforms are reported
  without the request URL, which can hold a token.
- Webhooks live behind a random 32-character key in the path, compared in
  constant time, and are refused (401) unless the platform's signature
  checks out: Telegram's secret token, Discord's Ed25519 signature (with a
  10-minute timestamp window), LINE's and WhatsApp's HMAC-SHA256, Twilio's
  HMAC-SHA1, and an HMAC-SHA256 from the email relay. Matrix is polled
  over TLS with the bot's token instead.
- Everything that comes in is untrusted: control characters are removed,
  it is cut at 4,000 characters, repeats are dropped by message id, the
  secret firewall runs over it before anything is posted, and it is
  rate-limited per channel and per person. Messages from people who
  haven't linked are ignored (only a valid code is acted on), so a bot
  can't be used to reach the team. Link codes are random, kept only as a
  hash, used once and expire in 15 minutes.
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

**Trusting the directory.** A device's MLS leaf is tied to its device
key, and clients check that each added device belongs to a member and
isn't revoked. But the directory of devices comes from the server: a
server that was taken over could list a device of its own under a
member's account. `e2ee_status` lists every device that can read the
space, so members can check, and every member's device can see the
commit that added it. Comparing device fingerprints is the way to be
sure.

**Not covered.** Files' keys have a place in the sealed message
(`attachment_keys`), but file encryption itself comes with attachments.
The local library on a device is encrypted at rest as before, with the
MLS state in it.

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


- **The server can read content** of ordinary spaces. It must, to enforce
  rules and search. Use an end-to-end encrypted space (below) when it
  mustn't.
- The server orders events and could withhold some; it can't forge them
  without a device key.
- Behind a reverse proxy, every sign-in comes from the proxy's address,
  so the rate limit is shared. Forwarded-address support is to do.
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
- There is no third-party audit yet. Do one before a public launch.
