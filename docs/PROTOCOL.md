# Protocol (draft, v1)

The protocol is open: anyone may write a server or client for it. The
reference types are in `crates/blastfurnace-proto`.

## Events

```json
{
  "id": "e_<base64url SHA-256 of the canonical event>",
  "event": {
    "v": 1,
    "space": "s_…",
    "author": "a_…",
    "device": "d_…",
    "ts": 1797241166378,
    "op": { "kind": "post_create", "post": "p_…", "title": "…", "body": "…", "post_type": "question", "no_bump": false }
  },
  "sig": "<base64url: Ed25519 signature (64 bytes) followed by ML-DSA-65 signature>"
}
```

- Canonical form: the `event` object as JSON with keys sorted and no
  insignificant whitespace. The id is the SHA-256 of those bytes.
- Ed25519 signs `smithy-event-v1` ‖ 0x00 ‖ canonical bytes; ML-DSA-65
  signs the canonical bytes with `smithy-event-v1` as its FIPS 204
  context. Both must verify.
- `ts` is the author's clock. Order comes from the host's sequence number.
- Ids: `s_` space, `a_` account, `d_` device, `p_` post, `c_` comment,
  `t_` task, `r_` run, `e_` event. New ids are 96 random bits in hex.
  Ids derived during a branch copy are a hash of the source and target,
  so every replica derives the same ones.
- Limits: body 256 KiB, title 300 characters.

## Operations (`op.kind`)

| kind | fields |
| --- | --- |
| `space_create` | name, topic, space_kind (open, closed, secret, dm), project |
| `space_update` | name?, topic?, archived? |
| `member_set` / `member_remove` | account, role? (guest, agent, member, admin, owner) |
| `post_create` | post, title, body, post_type, no_bump |
| `post_edit` | post, title?, body? |
| `post_set_state` | post, state (open, resolved, closed), answer? |
| `comment_create` | comment, post, parent?, body, comment_kind, anchor? |
| `comment_edit` | comment, body |
| `branch` | new_post, from_post, from_comment, title, mode (copy, move) |
| `task_set` | task, post, comment?, title, owner?, due?, status, priority, labels |
| `react` | target, emoji, on |
| `run_set` | run, post, agent, state, steps, summary?, request_comment?, result_comment? |
| `delete` | target (post or comment) |

## HTTP API

All bodies are JSON. Authenticated calls send `Authorization: Bearer <token>`.

| Method and path | Purpose |
| --- | --- |
| `GET /.well-known/smithy` | Server name, version, protocol, registration policy |
| `POST /v1/register` | handle, name, password, invite?, device key → token |
| `POST /v1/login` | handle, password, device key → token |
| `POST /v1/logout` | End this token |
| `GET /v1/me` | The signed-in account |
| `POST /v1/password` | Change password (ends every session) |
| `POST /v1/devices/{id}/revoke` | Revoke one of your devices |
| `GET /v1/directory` | Accounts and device keys, with a version |
| `GET /v1/events?since&wait&limit` | Long-poll for events you may see (wait ≤ 55 s) |
| `POST /v1/events` | Submit up to 200 signed events |
| `GET /v1/spaces/joinable` | Open spaces you aren't in |
| `GET /v1/spaces/{id}/events` | A space's history (backfill on join) |
| `POST /v1/spaces/{id}/hooks` | Make a forge webhook (space admins) |
| `POST /v1/admin/invites` | One-time invite code (server admins) |
| `GET /v1/admin/audit` | The audit log (server admins) |
| `POST /hooks/{id}` | Forge deliveries (signed with the hook's secret) |
| `GET/PUT /v1/admin/ai`, `/v1/admin/firewall`, `/v1/admin/anchor`, `/v1/admin/maesters` | Server settings (Master Smiths) |
| `GET /v1/firewall` | The firewall setting |
| `GET /v1/search` | Search the team's Library, memory and calendar |
| `GET /v1/library`, `GET/PUT/DELETE /v1/library/doc` | The Library |
| `GET /v1/memory`, `GET/PUT/DELETE /v1/memory/note` | The team's memory |
| `/v1/calendar…` | Team events, feeds, ICS (`/v1/calendar.ics`) |
| `GET/POST /v1/anchor` | Anchored threads and proofs; mark a thread |
| `POST /v1/dht`, `GET /v1/company`, `GET /v1/resolve` | Discovery (ping, find_node, find_value, store); this server's signed record; find another company |
| `GET/PUT /v1/desk`, `GET /v1/desks`, `GET/PUT /v1/desk/ticket`, `POST /v1/desk/reply`, `POST /v1/desk/link` | The Counter, for staff |
| `/v1/public/desk/{slug}…`, `GET /desk/{slug}` | The Counter and The Forecourt, for the public (stamps, tickets, forum, mail in) |
| `GET/POST /v1/spend`, `GET /v1/spend/lines`, `POST /v1/spend/import`, `GET/PUT /v1/spend/prices`, `DELETE /v1/spend/line/{id}` | Spend |
| `GET/PUT /v1/workflows`, `GET/POST/DELETE /v1/workflows/{id}` | Workflows: list, save, runs, run now, remove |
| `POST /v1/workflow-hook/{id}` | Start a webhook workflow (HMAC-SHA256 of the body in `X-Smithy-Signature`) |
| `GET/POST /v1/files`, `DELETE /v1/files/{id}`, `POST /v1/files/{id}/sync`, `GET /v1/files/{id}/sign-in`, `GET /v1/files/oauth` | File stores |
| `GET/POST /v1/tools`, `PUT /v1/tools/{id}/files`, `POST /v1/tools/{id}/review`, `POST /v1/tools/{id}/install` | Make me a tool |

## Discovery

A company's id is `c_` + SHA-256 of its hybrid (Ed25519 + ML-DSA-65)
public key. Its record (name, URL, key, time) is signed with the context
`smithy-company-record-v1` and kept in Smithy's own Kademlia table (K=20,
α=3) over `POST /v1/dht`. Any lookup result is checked against the id and
signature on the device, so a node can't lie about where a company is. A
public DHT or a DNS TXT record (`v=smithy1 id=c_… url=…`) is only a signpost.

The signpost on BitTorrent's DHT is a BEP 44 mutable item, salt
`smithy-bootstrap-v1`, value `{"v":1,"nodes":["https://…"]}` (under 1000
bytes), signed with an Ed25519 key derived from the company key for this
use alone (HMAC-SHA256 of the key with `smithy-signpost-v1`). `seq` is the
time in seconds. A server publishes it only with `--signpost`; others read
it with `--signpost-key <hex>` (the key is in `GET /v1/company`).

## Anchoring

Each anchored thread's hash is a leaf in a Merkle tree; the root, prefixed
`SMITHY1`, is written to a chain by the host's own command. Proofs are kept,
so any device can recheck a thread against the root on chain.

## Federation (planned)

Events are already self-certifying (signed by device keys that the
directory binds to accounts), so a space can be hosted by one server
and replicated by others. What remains is server-to-server
authentication, account addressing across servers (`@ken@example.com`)
and the rules for which server orders a shared space.
