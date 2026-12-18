# Flux: Buzz and Nostr

Linking a server with Buzz communities over Nostr.
Part of the [protocol reference](README.md).

## Flux: Buzz and Nostr (`flux`)

Flux links a server (a "furnace") with Buzz communities, Block's team
chat on Nostr, so a team can work in both. Each furnace has its own
secp256k1 key (BIP-340 Schnorr), kept in the encrypted database and
rotatable; it joins Buzz channels as a bot member and signs what it sends
there. Blastfurnace's own signatures stay hybrid Ed25519 + ML-DSA-65:
anything that crosses from Nostr keeps its Schnorr signature as evidence
and is marked **classical-signed**.

A Buzz channel is a NIP-29 group on a relay: its id is the `h` tag, its
type (`stream`, `forum`, …) a `t` tag on the relay-signed kind 39000.

| Route | |
|---|---|
| `GET /v1/flux` | `{enabled, pubkey, npub, company, endpoint, node, relays: [{url, state, authed, queued, failed, refused, last_event, relay_pubkey}], links, announcement}`; server admins also see each relay's `error` |
| `POST /v1/flux/rotate` | server admins: a new key; the old one is kept to sign edits and deletes of what it sent. Links (not a node's) go back to `pending` until each channel adds the new npub. `{pubkey, npub, previous}` |
| `PUT /v1/flux/node {relay?}` | server admins: run as a Flux node beside `relay` (see below); without it, stop. `{node}` |
| `POST /v1/flux/links {space, relays, group, mode?, name?, outbound?, backfill_hours?}` | Master Smiths (server admins), with @furnace in the space. `relays` is a list (or a comma-separated string) of up to 8 `wss://` addresses (`ws://` only to this machine); `group` the channel's id (the `h` tag); `mode` `forum` (default) or `stream`; `name` shown as `#name` until the relay's 39000 names it; `backfill_hours` (default 0: from now; at most 720) how far back to read. `{id, space, relays, group, mode, state: "pending", outbound, furnace: {pubkey, npub}, next}` |
| `GET /v1/flux/links?space` | `[{id, space, relays, group, group_id, mode, state, outbound, node, error, last_event, refused, queued, bridged, created_by, created_at}]` (members of the space, or server admins) |
| `DELETE /v1/flux/links/{id}` | Master Smiths and space admins; posts stay |
| `POST /v1/flux/identity/start {unlink?}` | `{challenge, expires_at, company, account, furnace: {pubkey, npub}, template, how}`; `unlink` forgets your key |
| `POST /v1/flux/identity/finish {event}` | your signed claim (an object, or its JSON as a string). `{pubkey, npub, account, attestation, event}` |
| `GET /v1/flux/policy?space` / `PUT /v1/flux/policy {space, buzz?, native_only?}` | a space's ApprovalPolicy; members read, space admins (and server admins) change. `{space, policy: {buzz, native_only}}` |
| `POST /v1/flux/approvals {post, action, summary?}` | reviewers, admins and owners of the post's space ask its linked channel. `{request, event, action, native, link}` |
| `GET /v1/flux/approvals?request&post` | `[{request, post, action, native, request_event, event, pubkey, account, approve, assurance, satisfies, reason, sig, at}]` |

Client actions: `flux_status`, `flux_link`, `flux_links`, `flux_unlink`,
`flux_rotate`, `flux_node`, `flux_identity_start`, `flux_identity_finish`,
`flux_policy`, `flux_approval_request`, `flux_approvals`.

**Linking a channel.** 1. A Master Smith links a space (`flux_link`); the
link is `pending` and the answer names the furnace's npub. 2. An admin of
the Buzz channel adds that npub to the channel as a bot member (NIP-29
kind 9000, or Buzz's member list). 3. The link turns `active` when the
relay accepts one of the furnace's events in the group, serves one back,
or names the furnace in a 9000, 44100 or 39002. Until then posts written
in the space wait in the furnace's outbox (the relay refuses them with
`restricted:`). A 9001 or 44101 removing the furnace sends the link back
to `pending` (a node's link to `removed`).

**Discovery.** When a link is made, after a rotation and at start, the
furnace publishes to every relay it uses:

- kind 0, its profile: `{name, display_name, about, website, bot: true}`;
- kind 10002 (NIP-65), its relays as `r` tags;
- kind 31640, the Flux announcement (addressable; `d` = company id):

```json
{"kind": 31640, "pubkey": "<furnace hex>",
 "tags": [["d", "<company id>"], ["blastfurnace", "<company id>"],
          ["endpoint", "https://furnace.acme.example"],
          ["r", "wss://relay.buzz.acme.example"],
          ["alt", "Blastfurnace Flux announcement"]],
 "content": "{\"name\":\"Acme\",\"company\":\"<company id>\",\"endpoint\":\"https://furnace.acme.example\",\"attestation\":{…}}"}
```

The attestation is the company key's statement that this Nostr key is the
furnace's:

```json
{"v": 1, "purpose": "furnace", "company": "<company id>", "pubkey": "<furnace hex>",
 "ts": 1797000000, "key": "<company public key, base64>", "sig": "<Ed25519 ‖ ML-DSA-65, base64>"}
```

`sig` signs the canonical JSON of `{v, purpose, company, pubkey, ts,
account?}` under the context `blastfurnace-flux-attestation-v1`; a reader
checks that the company id is the hash of `key` (as for the company
record) and both halves verify. `GET /v1/company` adds `flux: {pubkey,
npub, relays, announcement}` beside the signed company record, once Flux
has been used (the record itself is unchanged, so older verifiers still
check it).

**Relays.** The furnace keeps a WebSocket to each relay it uses. It
answers NIP-42 `AUTH` with a kind 22242 (`relay`, `challenge`), then
subscribes; a `CLOSED` or `OK` with `auth-required:` waits for the next
challenge. Per link it asks for kinds 5, 7, 9, 11, 1111, 9005, 4641,
40002, 40003, 45001 and 45003 with `#h` (since the last event seen, less
ten minutes), the relay-signed 39000–39002 for its groups, events naming
its key (`#p`: 31641, 4641, 9000, 9001, 39002, 44100, 44101), and
deletions, edits and reactions of what it bridged (`#e`). Every event's
id and signature are checked (NIP-01, BIP-340); a forged one is dropped
and counted (`refused` on the relay and link). The relay's own key comes
from its NIP-11 document (`self`, else `pubkey`); 39000–39002 from any
other key are ignored. Outgoing events go through a per-relay outbox
(kept across restarts): `OK true` or `duplicate:` removes one;
`auth-required:`, `restricted:`, `rate-limited:` and dropped sockets keep
it, retried after 30 seconds, doubling to an hour; any other refusal
marks it failed (shown in `queued`/`failed`). A dropped socket reconnects
after 1 s, doubling to a minute.

**Inbound.** In a `forum` link a root (Buzz kind 45001, or NIP-7D's 11)
becomes a Discussion post signed by @furnace, titled by its `title` tag
or first line; a reply (45003, NIP-22's 1111, or a 9 with thread tags)
becomes a comment under the comment its parent became, keeping the
nesting. Thread tags are read as NIP-10 marked `e` tags (`root`, `reply`;
Buzz's direct reply has only a `reply` tag), NIP-22's `E`/`e`, or the old
positional form. In a `stream` link the channel reads as a stream: each
UTC day has a post (`#design · 2026-12-17`, card `flux_stream`, fields
Source, Channel, Day) and each top-level message (9 or 40002) is a
comment on it, so any message can be branched into a post of its own;
replies nest as above. A reply whose parent hasn't been seen waits while
the parent is fetched (`REQ` by id). Text passes the secret firewall;
`nostr:npub1…` becomes `@handle` for a linked person (otherwise the name
in bold); `imeta` files arrive as `📎 [name](url)` links. Profiles (kind 0)
are fetched once for names. Every post and comment from Buzz carries:

```json
{"kind": "flux_message", "title": "Mia in #design",
 "fields": [{"label": "Source", "value": "Buzz"},
            {"label": "Channel", "value": "#design"},
            {"label": "From", "value": "Mia (npub1x7…k3dq)"},
            {"label": "Event", "value": "<event id, hex>"},
            {"label": "Signature", "value": "<Schnorr signature, hex>"},
            {"label": "Relay", "value": "wss://relay.buzz.acme.example"}]}
```

`From` is `Name (@handle)` for a linked person. The card has no actions;
the whole event (with its signature) is also kept in the server's link
table. An edit by the author (Buzz kind 40003, `e` = target) edits the
post or comment. A deletion by the author (NIP-09 kind 5), or a NIP-29
9005 from the relay's key or a channel admin (39001), deletes it (its
words are redacted, as for any delete); a deletion by anyone else is
ignored. Reactions (NIP-25 kind 7; the last `e` is the target) are
mirrored as @furnace's reaction while anyone in Buzz has them: `+` (or
empty) is 👍, `-` 👎, anything else the emoji itself.

**Outbound.** A post written in a linked space goes to the space's first
`outbound` link, as a 45001 in a forum (a 9 in a stream) with tags `h`,
`title` and `["blastfurnace", company, post id, author account]`, content
`**Title**\n\nbody\n\n— Name`. A comment goes to its post's thread as a
45003 (forum) or 9 (stream), `**Name:** body`, with Buzz's thread tags
(`["e", root, "", "reply"]` for a direct reply; `["e", root, "", "root"]`
and `["e", parent, "", "reply"]` below that) and `p` tags for the people
answered. `@handle` of a linked person becomes `nostr:npub1…` with a `p`
tag; files go as links in the text. Edits go as 40003, deletes as kind 5
(`e`, `k`, `h`), signed by whichever furnace key sent the original. A
reaction here is sent once per target and emoji (as the furnace) while
anyone here has it and taken back with a kind 5 when nobody does. Text
passes the outbound firewall (secrets always redacted). @furnace's own
events and system comments are not sent; our events served back are not
filed again.

**Identity links (NostrIdentityLink).** A two-way proof that a Nostr key
is an account: 1. `flux_identity_start` gives a challenge (30 minutes)
and a claim to sign. 2. The person signs it with their key (Buzz's
"link yourself", or any NIP-07 signer):

```json
{"kind": 31641, "pubkey": "<person hex>", "content": "I am Blastfurnace account <account> on <company>.",
 "tags": [["d", "<company>:<account>"], ["blastfurnace", "<company>", "<account>"],
          ["p", "<furnace hex>"], ["challenge", "flux-…"], ["alt", "Blastfurnace identity link"]]}
```

3. They send it with `flux_identity_finish`, or publish it to a linked
relay (the furnace sees it by its `p` tag). The furnace checks the
signature, account, furnace key, challenge and age (a day; ten minutes
into the future), then publishes its half, a kind 31642 signed by the
furnace whose content is an attestation (`purpose: "identity"`,
`account`) by the company key, tags `d` and `p` = the person's key, `e` =
the claim, `["blastfurnace", company, account]`. An account has one key
and a key one account; linking again replaces it. A linked person's
messages show as them (`From: Name (@handle)`), mentions reach them, and
their approvals can count.

**Approvals.** `flux_approval_request` posts a kind 4640 to the post's
channel (tags `h`, `d` = request id, `["blastfurnace", company,
request]`, `action`, `native: "true"|"false"`). Members answer with a
kind 4641: content `approve` or `reject` (also `yes`/`no`/`+`/`-`), tags
`h`, `e` = the request event, `p` = the furnace. Each answer is recorded
with `assurance: "classical-signed"` and its signature, and @furnace adds
a system comment to the post with a card:

```json
{"kind": "flux_approval", "title": "Ken: Approve deploy (from Buzz)",
 "fields": [{"label": "Source", "value": "Buzz"}, {"label": "From", "value": "Ken (@ken)"},
            {"label": "Decision", "value": "Approve"}, {"label": "Action", "value": "deploy"},
            {"label": "Assurance", "value": "classical-signed (BIP-340 Schnorr)"},
            {"label": "Counts", "value": "Yes"},
            {"label": "Event", "value": "<hex>"}, {"label": "Signature", "value": "<hex>"},
            {"label": "Relay", "value": "wss://…"}]}
```

An answer counts (`satisfies`) only from a linked identity who is a
member of the space, and only if the space's ApprovalPolicy lets Buzz
answer that action. The policy is `{buzz: true, native_only: ["release",
"merge_main", "money", "delete"]}` by default: those actions need a
native (ML-DSA) approval in Blastfurnace whatever Buzz says; `buzz:
false` makes every Buzz approval advisory. The policy when the answer
arrives applies. Nothing in Blastfurnace acts on a Buzz approval by
itself; integrations read `flux_approvals`.

**Flux node.** `blastfurnace-server serve --flux-node wss://relay…` (or
`BLASTFURNACE_FLUX_NODE`, or `PUT /v1/flux/node`) runs the server as a
sidecar beside a Buzz relay, a Bot member using Nostr (and the relay's
NIP-11 over HTTP) only. Channel admins choose what it shares: when they
add the furnace's npub to a channel, the node makes a Closed space for it
(owned by @furnace, with the server's admins as owners), named from the
channel's 39000 (`Buzz <id>` until that arrives, then renamed), in the
channel's mode (`stream` unless its `t` says `forum`), and an active
link reading the last hour. Removing the furnace
stops it (`removed`); the space stays. `--flux-node off` stops a node.

**Event kinds.** Read: 0, 5, 7, 9, 11, 1111, 9000, 9001, 9005, 39000,
39001, 39002, 40002, 40003, 44100, 44101, 45001, 45003. Written: 0, 5, 7,
9, 10002, 22242, 40003, 45001, 45003. Flux's own (provisional until
registered as a NIP): 4640 approval request, 4641 approval answer, 31640
announcement, 31641 identity claim, 31642 identity attestation.

**What was checked and what was assumed.** Event ids, signatures and
NIP-19 encodings are tested against NIP-01's serialisation, BIP-340's test
vectors 0–6 and NIP-19's examples. Buzz's kinds (9, 40002, 40003, 45001,
45003, 44100, 44101, 9005), its `h`-tag channels, its thread tags and its
channel types are as Buzz's NOSTR.md and SDK describe them; Flux has not
been run against a live Buzz relay. Assumed: that Buzz accepts a NIP-25
reaction and NIP-09 deletion carrying an `h` tag in a channel; that the
39000 `t` tag carries the channel type; that the bot role lets the furnace
post in forum and stream channels; that Buzz's file `imeta` has `url` and
`name`/`alt` entries. Flux's kinds 4640–4641 and 31640–31642 are its
own.

**Not here yet.** The Buzz-side plugin (a React panel that shows the
furnace's announcement, verifies its attestation and offers "link
yourself" and approve/reject buttons) and hosting Blastfurnace agents
through buzz-acp are left to the Buzz side; both only need the events
above. Files are links, not Blossom uploads. Approvals from Buzz are
recorded, not acted on.

