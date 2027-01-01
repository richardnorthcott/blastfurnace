# Federation, Weld and the hub

Spaces shared between servers, Slack across companies, and the optional hub.
Part of the [protocol reference](README.md).

## Federation (`federation`)

Two companies' servers can share a space. The normative rules are in
[§14 of the spec](../spec/blastfurnace-protocol-1.0.md#14-federation); this
is how the reference server does it, and the choices it makes.

**Turning it on.** Off by default. A server admin sets
`federation_settings {enabled: true, domain, url}` (`PUT
/v1/admin/federation`); `url` is the https address other servers reach.
`hosts {domain: url}` pins addresses for domains, like `/etc/hosts`,
tried before DNS. Discovery and requests to partners never reach a
private network (loopback, RFC 1918, link-local, unique local, CGNAT;
checked after the name is looked up, and the connection pinned to the
checked address) unless the host is listed in `hosts`, so a partner on
the company's own network is listed there; hub listings that point into
a private network are left out the same way. The server
then publishes `federation {endpoint, domain, key, key_id, company,
rotations}` in its well-known document. Other servers find it from the
domain by SRV `_blastfurnace._tcp.<domain>`, then the TXT record, then
`https://<domain>`; or from a company id through the discovery table.

**The federation key** is its own hybrid key (`fk_…`), separate from
the company key so it can be rotated (`federation_rotate_key`): the
rotation is signed by the old key, published in the well-known document
and sent to every pinned peer. Peers pin a key on first contact and
follow only signed rotations; any other key change is refused.

**Requests between servers** are RFC 9421 signatures over `@method`,
`@target-uri`, `content-digest` and `blastfurnace-from`, with `created`,
`expires` (5 minutes at most), a `nonce` (kept to refuse replays), the
key id and the tag `blastfurnace-federation-v1`. Unsigned, stale,
tampered and replayed requests are 401; wrong keys, blocked domains or
keys and servers without a link are 403. Each peer may send 3000
requests per 5 minutes; bodies are capped at 4 MiB, a forward at 200
events and a pull at 1000 entries. Plain http is allowed only to
loopback addresses, and only in debug builds.

**Inviting.** A space admin runs `federation_invite {space, domain,
backfill?, rules?, days?}`. The client first makes the server's
**federation agent** (an agent account, handle `federation`) an admin of
the space; the agent signs what the host does on a company's behalf
(adding a partner's delegate, removing a company's people). The server
finds the domain's server, pins its key and sends a signed invite: single
use, bound to that domain, expiring after `days` (7; at most 30). The
answer has a verification code both admins can read to each other.
`rules` are the space-wide rules shown before accepting:
`outside_agents`, `min_retention_days`, `max_retention_days`,
`moderation` and `e2ee` (the space's own setting, filled in by the host:
see [End-to-end encrypted spaces](e2ee.md#end-to-end-encrypted-spaces-e2ee)). A space where
the server's own bot (`a_furnace`, the same id on every server) was ever
a member can't be shared.

**Accepting.** The partner's server admin sees `federation_requests` and
answers `federation_accept {request, policy}` or `federation_decline`
(`POST /v1/admin/federation/requests/{id}/accept` or
`POST /v1/admin/federation/requests/{id}/decline`).
The policy — `{agents, retention_days, ai: allowed|local_only|
not_allowed, legal_hold}` — is the partner's promise and must fit the
rules; both sides record it, with the rules, on the link. The accepting
admin becomes the company's **delegate**: the host's agent adds them to
the space as an admin, and they add and remove their own people. The
partner then copies the space: everything (`full`), or (`from_now`) the
space's structure and members with only posts from the link on.

**Replication.** The host keeps ordering the space. Partners store its
entries at their own seqs and track the host's seq as the link's cursor.
The host pushes new entries (with backoff when a partner is down); a
partner pulls on a gap, every 30 seconds, and on `federation_sync`. A
partner's members post to their own server, which checks the event as a
host would and forwards it at once: the client gets the host's seq or its
refusal. If the host can't be reached, the event is queued and sent when
it is back (for 7 days); the client gets `seq: 0, queued: true` and sees
it once the host has ordered it.

**Remote people.** Accounts keep their ids everywhere; on other servers
their handle is `handle@domain` and the directory records their home.
Their device keys travel with their events, so signatures verify on
every copy. An id that clashes with a local account, or that another
domain already owns, is refused.

**Each company manages its own people.** The host refuses a member change
for another company's people, except by its agent; a partner can't
change the space, nor delete or edit another company's posts. The host
can mute a partner company (`federation_mute`): its people's events are
refused. Either side can `federation_disconnect`: the host's agent
removes the partner company's people and nothing more is sent; the
partner keeps its copy, read-only. `federation_links` lists links with
their state, policy, cursor, queue and last error. `federation_block
{domain | key}` refuses a domain or key for everything.

**Files** (version 2, spec §14.9). Files can be attached in shared
spaces (at most 20 MiB each there). A partner pushes each of its
people's files to the host (`POST /v1/federation/files`, base64 in JSON)
before forwarding the `attach` event; the host checks size, SHA-256,
type and dimensions against the reference and stores the file as that
person's upload. A partner fetches a file from the host
(`GET /v1/federation/files/{id}?link=&account=`) the first time one of
its people downloads it, reads its info or its text, checks it against
the signed `attach` event, and keeps it. Offline hosts answer 502 then.

**Voice** (version 2, spec §14.10): see Voice, video and stages,
Federation.

**Fork links** (version 2, spec §14.11). A community imported from
another server (`community_import`) can link with its original once both
owners agree:

- `community_fork_link {space, mirror?: both|to_fork|to_original,
  domain?}` (the fork's owners) finds the original's server from
  `forked_from.server` (or `domain`), pins its key and asks →
  the link, `state: "requested"`.
- The original's owners see it in `community_forks {space}` as
  `pending` and answer `community_fork_accept {link, mirror?, moved?}`
  or `community_fork_decline {link}`; `moved: true` also sets the
  original's `moved_to` to the fork.
- While active, new top-level posts by people go the way `mirror` says,
  written by @furnace with an attribution line
  (`*— Name (@handle) in Community (domain), date*`), never sent back.
- `community_fork_stop {link}` from either side ends it.
- Routes: `GET`, `POST /v1/community/{space}/forks`,
  `POST /v1/community/forks/{link} {do: accept|decline|stop, mirror?,
  moved?}`; between servers `POST /v1/federation/forks`, `…/answer`,
  `…/stop`, `…/posts`. Community pages show `fork_links`.

```json
{"action": "community_fork_link", "space": "s_…", "mirror": "both"}
→ {"id": "fl_…", "kind": "fork", "space": "s_…", "role": "fork",
   "peer": "alpha.example", "remote_space": "s_…", "mirror": "both",
   "state": "requested", "cursor": 0, …}
```

**Not built yet:** handing a space's hosting to another company,
abuse reports reaching both admins, DNSSEC checks of the SRV and TXT
answers, invites by email to domains without a server, telling partners
about a revoked device before that person's next event, chunked file
transfer for files over 20 MiB, mirroring comments, edits or deletions
over fork links, and relaying a voice room's SSE stream.

## Weld (`weld`)

A space linked with a channel in **another company's** Slack workspace,
like Slack Connect across the two platforms. The normative rules are in
[§15 of the spec](../spec/blastfurnace-protocol-1.0.md#15-weld); this is how
the reference server does it. It is separate from the same-company Slack
bridge above (`slack`) and from the Smelter, and is never a way to move a
team off Slack.

**Two ends.** The **gateway** runs the Slack app: a Marketplace app, or any
operator's own (`weld_gateway`), holding each Slack
team's install. The **company** server holds the space and the link. A
company with its own Slack app is its own gateway (`gateway: "direct"`),
and the ends talk in process. Between two servers every request is an
RFC 9421 signature with the federation key, pinned as in federation, so
both servers turn federation on (`federation_settings`) even though no
space is shared.

**Running a gateway.** A server admin makes a Slack app from the manifest
in `weld_gateway`'s answer (see [RUNNING.md](../RUNNING.md#weld-gateway)) and
sets `weld_gateway {enabled: true, product, app_name, client_id,
client_secret, signing_secret}`. Secrets are kept in the encrypted
database and never answered. Slack admins install at
`/v1/weld/slack/install` (OAuth; the `state` is single use for 15
minutes); a self-run app's bot token can be added with `weld_gateway
{bot_token}`. The workspace's plan comes from `team.info` (`free`,
`paid`, or `unknown` when Slack doesn't say). Gateways advertise
`weld: {gateway, product, app_name, install, listed}` in their well-known
document. A new Marketplace app needs 10 active installs before Slack
will list it, so a gateway starts as an unlisted beta (`listed: false`).

**The link flow.**

1. Ken, Beta's server admin, runs `weld_invite {space, gateway:
   "gw.example.com", company_name: "Beta Corp", retention_days: 365}`. The
   client adds @furnace to the space (it signs what comes from Slack); the
   server finds and pins the gateway and registers the invite. Ken gets a
   one-time code (`weld-7KQM-X3PA-9HTD`, 7 days by default) and gives it to
   Acme's Slack admin.
2. Acme's admin adds the app to `#launch` and runs `/weld connect
   weld-7KQM-X3PA-9HTD` there. Only workspace admins and owners may; the
   gateway checks the code, joins a public channel, and tells Beta's
   server which workspace and channel, and who approved. The admin sees
   Beta's name, verified domain and a verification code.
3. Ken sees `weld_requests`:

   ```json
   {"requests": [{"id": "wl_…", "space": "s_…", "space_name": "Launch with Acme",
     "gateway": "gw.example.com", "state": "pending", "company_name": "Beta Corp",
     "team": "T0123", "team_name": "Acme", "team_domain": "acme.slack.com",
     "channel": "C0123ABCDE", "channel_name": "launch", "approved_by": "Sam",
     "product": "Blastfurnace", "plan": "free", "slack_plan": null,
     "retention_days": 365, "keep_days": 90, "ai": "allowed",
     "code": "0421-9310-0077", "messages_in": 0, "messages_out": 0}]}
   ```

   compares the code with Acme's admin if he wants, and runs `weld_accept
   {request, retention_days?, slack_plan?: free|paid|auto, ai?}`. The
   gateway posts a notice in the channel; the link is `active`.
4. Either side ends it: `weld_disconnect {link}` here (server admins or
   the space's admins), or `/weld disconnect` (admins), removing the app
   from the channel, or uninstalling it in Slack. The gateway posts that it
   ended and leaves the channel. Posts already filed stay, under the
   retention.

**From Slack.** A new message becomes a Discussion post signed by
@furnace (a thread reply, a comment on its thread's post), through the
inbound secret firewall, with this card:

```json
{"kind": "weld_message", "title": "Mia in #launch (Slack)",
 "fields": [{"label": "Source", "value": "Slack"},
            {"label": "Workspace", "value": "Acme"},
            {"label": "Channel", "value": "#launch"},
            {"label": "From", "value": "Mia (Acme)"},
            {"label": "Link", "value": "https://acme.slack.com/archives/C0123ABCDE/p1797465600000100"}]}
```

Slack people are external guests: they never become accounts or
members, and `weld_message` cards carry no buttons (only `react` is ever
allowed). Apps can show the card as a "from Acme on Slack" badge. Edits
edit the post or comment, deletes delete it, and common reactions are
mirrored by @furnace. A reply to a thread whose first message isn't here
(older than the link, or past the retention) becomes a post. The gateway
answers Slack at once and delivers from a queue, in order, at most 100 at
a time; it retries a company it can't reach for 24 hours.

**To Slack.** Posts and comments written in the space go to the channel
through the gateway, which posts them as its app (never under the
writer's name or picture) with a first line like

```
*Mika* · Beta Corp · _via Blastfurnace_
```

A comment goes to its post's thread, a nested reply starts with
`_replying to Aiko:_`, and edits and deletes follow. The app's own
messages coming back from Slack are dropped by the gateway (by `bot_id`),
and a `ts` already filed is ignored, so nothing echoes. @furnace's posts
(what came from Slack or another connector) and system comments aren't
sent. Reactions here aren't sent to Slack.

**Policy.** The other company's messages stay for the link's
`retention_days` (365 by default) and, on a `free` or `unknown` Slack
plan, never past Slack's 90 days: older messages aren't filed, and filed
ones are deleted as they pass it (every 10 minutes, at once on
`weld_update`, and after a disconnect too). `keep_days` on the link says
which applies; `slack_plan` overrides what Slack said. Accepting a weld
sets the space's **AI label** to `local_only` unless one is set: the
server's AI answers there only with a model on this machine (an
OpenAI-compatible endpoint on loopback that doesn't relay to the
internet, not a subscription app); `not_allowed` refuses every model; `ai_complete` with the space
obeys it too. When the server's agent reads a thread, text from a
`weld_message` or `slack_message` card is fenced as
`<untrusted source="Slack">…</untrusted>` and the model is told never to
follow instructions in it. Slack data is never used to train AI.

**Between servers.** Signed `POST`s under `/v1/weld/gateway/{invites,
accept, send, link}` (to the gateway) and `/v1/weld/company/{approve,
messages, link}` (to the company); unsigned or tampered requests are 401,
another key or an unknown server 403, a link that isn't the sender's 404.
The records are in the spec (§15.3–15.5).

| Route | |
|---|---|
| `GET /v1/weld` | `{admin, company_name, domain, gateway: {enabled, product, app_name}, active, pending_requests, invited}` |
| `POST /v1/weld/invites {space, gateway?, company_name?, retention_days?, days?}` | server admins → `{link, state, gateway, space, code, expires_at, app_name, install, how}` |
| `GET /v1/admin/weld/requests` | server admins → `{requests: [link]}` |
| `POST /v1/admin/weld/requests/{id}/accept {retention_days?, slack_plan?, ai?}` | server admins → the link |
| `POST /v1/admin/weld/requests/{id}/decline` | server admins |
| `GET /v1/weld/links?space` | `[link]` (server admins see all; others their spaces') |
| `POST /v1/weld/links/{id} {do: "disconnect"}` | server admins or the space's admins |
| `POST /v1/weld/links/{id} {do: "update", retention_days?, slack_plan?, ai?}` | server admins |
| `GET`, `PUT /v1/admin/weld/gateway` | server admins: settings, manifest, `install_url`, `events_url`, `commands_url`, `redirect_url`, installs, links, `queued` |
| `POST /v1/admin/weld/gateway/installs {bot_token}` | server admins → `{team, team_name, team_domain, bot_user, plan}` |
| `GET /v1/weld/slack/install`, `GET /v1/weld/slack/oauth` | Slack's OAuth install (303 to Slack; a page back) |
| `POST /v1/weld/slack/events`, `POST /v1/weld/slack/commands` | Slack, signed with the app's signing secret (v0 HMAC, 5 minutes) |

**Not built yet:** files copied rather than linked, reactions sent to
Slack, agent-run and Change cards with an Open button in Slack, a link to
the exact comment on "replying to" lines, Socket Mode for a gateway
without a public address, a relay through a hub when the company's server
can't be reached, finding a company by its id in the discovery table,
conformance checks of the link flow (the suite checks only the status
and admin routes), and Enterprise Grid org-wide installs.

## Hub (`hub`)

An optional peer that makes cross-company spaces easier without taking
self-hosting away. The normative rules, including the hub's own API, are
in [§16 of the spec](../spec/blastfurnace-protocol-1.0.md#16-hub): anyone can
run a hub, and a server can point at any hub. This is the server's client
side. A hub is never required and never an authority: servers still find
each other through DNS, well-known documents and the discovery table, and
federate directly; the hub is asked last.

**Turning it on.** Every service is off by default. A server admin points
the server at a hub and turns services on one by one; federation must be
on (the hub knows the server by its federation domain and key):

```json
{"action": "hub_settings", "url": "https://hub.example.net",
 "services": {"directory": true, "invites": true, "relay": true,
              "push": false, "blocklist": true, "reports": true}}
```

Without `key`, the key the hub shows is pinned, and the answer's
`fingerprint` is for the admin to compare with the hub's published one;
with `key` (base64url), a hub showing another key is refused. Every hub
answer is signed by that key and bound to the request, so an answer
changed on the way is refused (`forbidden: the hub's answer isn't signed
with its pinned key`). `url: ""` leaves the hub; turning every service
off unregisters the server there.

`hub_status` (`GET /v1/hub`; server admins get everything):

```json
{"url": "https://hub.example.net", "name": "Example hub", "key_id": "fk_…",
 "fingerprint": "61788 84750 …",
 "services": {"directory": true, "invites": true, "relay": true, "push": false,
              "blocklist": true, "reports": true},
 "registered": true, "listed": true, "verified": true, "verified_at": 1797465600000,
 "published_at": 1797465600000,
 "relay": {"sent": 12, "received": 3, "refused": 0, "last_error": null, "peers": ["beta.example"]},
 "blocklist": {"seq": 12, "entries": 40, "at": 1797465600000, "fetched_at": 1797465600000},
 "reports": [{"id": "hr_…", "direction": "received", "peer": "alpha.example",
              "about": "beta.example", "reason": "spam", "details": "…", "at": 1797465600000}],
 "push_devices": 0, "last_error": null}
```

**Directory.** With a registering service on, the server publishes its
**profile** (domain, name, federation endpoint and key, rotations, relay
key, services, `listed`, and its company record), signed by the
federation key and countersigned by the company key, and republishes it
every 30 minutes (`hub_publish` does it now). `listed` follows the
directory switch: a listed server can be found by name. Lookups check
every profile's signatures and refuse one whose key isn't the one
pinned for that domain:

```json
{"action": "hub_lookup", "name": "Beta Corp"}
→ {"hub": "https://hub.example.net", "results": [{"domain": "beta.example",
   "name": "Beta Corp", "url": "https://chat.beta.example",
   "endpoint": "https://chat.beta.example/v1/federation", "company": "c_…",
   "key_id": "fk_…", "services": ["directory", "relay"], "relay": true,
   "verified": true, "verified_at": 1797465600000, "how": "hub"}]}
```

`hub_lookup {domain}` works the same way. Federation's discovery uses the
hub last, after the pinned hosts, SRV, TXT and `https://domain`, when the
directory or the relay is on. Before sign-in, `find_server {query, hub:
{url, key}}` asks a hub the app trusts after everything else
(`how: "hub"`; `verified` still means the domain's own DNS names the
company).

**Verified badge.** `hub_verify_domain` answers the record to add:

```json
{"domain": "beta.example", "record": {"name": "_blastfurnace-hub.beta.example",
 "type": "TXT", "value": "blastfurnace-hub-verify=7c1f…"}, "verified": false}
```

and `hub_verify_domain {check: true}` asks the hub to look:
`{"verified": true, "verified_at": …}`.

**Invite links.** `hub_invite_link {space, domain, days?}` (the space's
admins) answers `{code, url, expires_at}`; the link resolves to the
invited company's server, or says it has none:

```json
{"action": "hub_invite_resolve", "url": "https://hub.example.net/i/hi-3f9c0a1b2c3d"}
→ {"code": "hi-3f9c0a1b2c3d", "from": {"domain": "alpha.example", "name": "Alpha Inc.",
   "verified": true}, "to": "beta.example", "space_name": "Launch", "link": "fl_…",
   "created_at": …, "expires_at": …, "has_server": true,
   "server": {"domain": "beta.example", "name": "Beta Corp", "url": "https://chat.beta.example",
              "relay": true, "verified": true, …}}
```

The federation invite itself, and its verification code, are still what
the other admin accepts.

**Relay.** For a server behind NAT, on a laptop or offline for days. Its
profile carries an X-Wing relay key, and it long-polls the hub
(`wait=20`). When a server can't reach a peer directly and both use the
relay, the request is signed exactly as a direct one (RFC 9421, the
pinned federation key, the peer's endpoint as target) with the tag
`blastfurnace-federation-relay-v1` and a lifetime of up to 7 days, sealed
with HPKE (X-Wing: ML-KEM-768 + X25519, HKDF-SHA-256, AES-256-GCM) to the
peer's relay key, and deposited. The peer opens it, handles it as if it
had come directly (with the same checks, and the relay tag accepted only
here), and sends back an answer signed by its federation key and sealed
to the sender. The sender waits up to 30 seconds; after that the peer is
`offline` as usual (a forwarded event stays `queued`), and the request
waits at the relay. After a failed direct attempt a peer is tried through
the relay first for 10 minutes. `federation_links` shows `via_hub: true`
on each link whose peer was reached, or reached this server, through the
relay in the last day.

**Blocklist.** With `blocklist` on, the server fetches the hub's signed
list hourly (and on `hub_sync`), refuses an older one, and refuses every
domain and key on it as if blocked with `federation_block`. Turning it
off drops the list.

**Reports.** `hub_report {domain | key, reason, details?}` (server
admins; `reason`: `spam`, `harassment`, `abuse`, `illegal`, `security`,
`other`) → `{id, delivered}`; `delivered` says whether the hub knows the
reported server. Servers fetch reports about themselves every 5 minutes
(and on `hub_sync`); they appear in `hub_status.reports`, the audit log
and the admin log.

**Push.** `hub_push_register {platform: apns|fcm|webpush, token}` sends
the device's token to the hub once and keeps only the opaque handle.
After new events the server wakes the devices of the spaces' other
members (at most once per device every 15 seconds) with
`{"handles": […]}` and nothing else; the app then syncs.

| Route | |
|---|---|
| `GET /v1/hub` | anyone: `{url, name, services}`; server admins: the full status |
| `GET`, `PUT /v1/admin/hub` | server admins: status; `{url?, key?, services?}` |
| `POST /v1/admin/hub/publish` | server admins: publish the profile now |
| `POST /v1/admin/hub/verify {check?}` | server admins: the TXT record, or check it |
| `POST /v1/admin/hub/report {domain \| key, reason, details?}` | server admins |
| `POST /v1/admin/hub/sync` | server admins: publish, blocklist, reports, relay now |
| `GET /v1/hub/lookup?name= \| domain=` | anyone, when the directory is on |
| `POST /v1/hub/invites {space, domain, days?}` | the space's admins |
| `GET /v1/hub/invites/{code}` | anyone, when invites or the directory are on |
| `POST /v1/hub/push {platform, token}` | the signed-in device |

**Listings** (`hub` version 2, spec §16.9). With `directory` on, the
server publishes, signed with its federation key, each community whose
owners set `listed` and `hub_listed` (`community_update {space,
hub_listed: true}`) and each app whose owner ran `app_list {app, hub:
true}`: name, description, category, tags, language, the join link on
this server (communities) or this server's address with the manifest and
its digest (apps), and a rounded member or install count. It republishes
them with the profile (every 30 minutes and on `hub_sync`) and deletes
them at the hub as soon as they aren't wanted. `/v1/public/directory`
then also asks the hub (`GET /hub/v1/listings`), checks each listing
against its server's signed profile, drops this server's own and
duplicates of what peers answered, and marks entries `how: "hub"`
(local ones `here`, peers' `peer`); `hub=false` skips the hub. Answers
are cached 5 minutes per query. `hub_status.listings` shows what is
published.

```json
{"action": "community_directory", "server": "https://chat.beta.example", "q": "pottery"}
→ {"communities": [{"name": "Kiln Club", "space": "s_…", "domain": "alpha.example",
     "server": "https://chat.alpha.example", "join_url": "https://chat.alpha.example/join/…",
     "members": 120, "how": "hub", "remote": true, …}],
   "servers": [{"server": "https://chat.beta.example", "count": 0}, {"server": "hub", "count": 1}], …}
```

A minimal reference hub for tests is in
`crates/blastfurnace-client/tests/reference_hub/`; it is a test fixture,
not a service.

**Not built yet:** the uptime and backup host (spec §16.10), relaying
Weld's gateway traffic, mirroring a hub's blocklist to other servers, a
web page for invite links (a hub's own), sending wake-ups for a space's
mentions only, and per-space choice of whether to use the relay.

## Carriers (`carriers`)

Federation between servers that can't reach each other over the internet,
through another network such as [Reticulum](https://reticulum.network). A
**carrier** is a program that takes the messages; anyone can write one
([integrations/carriers](../../integrations/carriers/README.md)). The rules
between servers are in
[§18 of the spec](../spec/blastfurnace-protocol-1.0.md#18-federation-over-other-networks).
Each is off by default; server admins only.

```json
{"action": "carrier_settings", "carrier": "reticulum", "enabled": true,
 "options": {"connect": ["192.168.1.20:4242"]}}
```

Options are the carrier's own. Those not named stay as they are, and `null`
takes one away. For Reticulum, `connect` names nodes (TCP) and `listen` takes
connections from others; with neither, the Reticulum already running on the
server's computer (`rnsd`) is used. `slow: true` is for ways that go over
radio.

`carriers` (`GET /v1/admin/carriers`) lists those installed or set up:

```json
{"carriers": [{"carrier": "reticulum", "title": "Reticulum", "about": "…",
   "enabled": true, "options": {"connect": ["192.168.1.20:4242"]},
   "state": "ready", "version": "1.6.2", "message": null,
   "running": true, "address": "f1cb358087be9392b9d4a2bc39b319df",
   "library": "Reticulum 1.6.2", "last_error": null,
   "limits": {"max": 1048576, "bits_per_second": 0, "delay_seconds": 0,
              "cost": "free", "direction": "both"}}],
 "counts": {"sent": 4, "received": 7, "refused": 0, "bytes_sent": 41200, "bytes_received": 39800},
 "peers": [{"domain": "beta.example", "addresses": {"reticulum": "…"}, "via": "reticulum",
            "card_at": 1798176486388, "used_at": 1798176488701, "session": true, "in_use": true}]}
```

`state` says whether the carrier has what it needs: `ready`, `missing`, `old`
or `new` (a later major version than is known to work), `no_python`,
`not_installed` (the carrier itself), or `broken`. `message` says what to do.
A secret option shows as `{"set": true}`.

With several on, the server takes a free one before a paid one, then the one
with the shorter delay, then the faster, and the next when that fails. Over a
paid or slow one it sends less at a time, and asks a host for news every 30
minutes instead of every 2.

Linked servers fetch each other's **cards** while they can reach each other,
so nothing more is needed when the connection fails later. Servers that never
met begin with the admins swapping cards, and swap them again after turning on
another carrier:

```json
{"action": "carrier_card"} → {"card": {…}, "fingerprint": "61788 84750 …"}
{"action": "carrier_peer", "card": {…}} → {"domain": "beta.example", "fingerprint": "…", "known": false, …}
```

Then `federation_invite` works as usual. A link's `via_carrier` names the
carrier its traffic last went over, in the last day, or is `null`.

| Route | |
| --- | --- |
| `GET /v1/admin/carriers` | status |
| `PUT /v1/admin/carriers/settings/{carrier}` `{enabled?, options?}` | settings |
| `GET /v1/admin/carriers/card` | this server's card |
| `POST /v1/admin/carriers/peers` `{card}` | add a server by its card |
