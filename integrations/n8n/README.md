# n8n-nodes-smithy

Use [Smithy](https://www.enfour.com/smithy/) in [n8n](https://n8n.io):
start workflows from what happens in a workspace, and post, reply and make
tasks there. It works with any Blastfurnace server that has the feature
`integrations.events` (1.0.2 and later).

## Installation

On your own n8n, an owner or admin opens **Settings**, then **Community
nodes**, then **Install**, and enters `n8n-nodes-smithy`.

To build and install it by hand instead, then restart n8n:

```bash
cd integrations/n8n
npm ci
npm run build
npm pack
mkdir -p ~/.n8n/nodes
cd ~/.n8n/nodes
npm install /path/to/n8n-nodes-smithy-1.0.0.tgz
```

In Docker, `~/.n8n` is `/home/node/.n8n`.

n8n Cloud takes only community nodes that n8n has verified, and this one
isn't yet. It can still work with Smithy through n8n's own nodes: subscribe
a **Webhook** node's address
([how](../../docs/protocol/integrations.md#hearing-what-happens-integrationsevents)),
and post with an **HTTP Request** node that has the token as Bearer Auth.

## Credentials

1. In Smithy, open **Settings**, then **Integrations**, then **New Token…**.
2. Pick the workspaces n8n may reach, and what it may do:

   | Permission | Needed for |
   |---|---|
   | See new activity | both triggers, and **Event: Get Many** |
   | Write posts | **Post: Create** |
   | Reply | **Reply: Create** |
   | Add tasks | **Task: Create**, **Task: Set Status** |
   | Upload files | attaching files |
   | Read posts | **Post: Get** |

3. In n8n, add a **Smithy API** credential with the server's address and
   the token.

On a Mac, Smithy 1.0 can do steps 2 and 3 for you: under **For**, pick n8n,
and give it n8n's address and an n8n API key that can read, create and
update credentials. It makes the credential in n8n, and puts a new token
there before the old one ends.

A server may end tokens after a time, usually 90 days. By hand, **Replace…**
in Smithy makes a new one; paste it into the credential before the old one
stops.

## Nodes

- **Smithy Trigger** starts a workflow the moment something happens. The
  server must be able to reach n8n. If n8n is on a private network or
  Tailscale, an admin of the server lists it under **Private hosts webhooks may reach**
  (`outbound_lan_allow`, for example `n8n.lan:5678`, or `100.64.0.0/10`
  for every machine on your Tailscale network). n8n must know its own
  address too: set `WEBHOOK_URL` to the one the server uses.
- **Smithy Polling Trigger** asks the server for news, at most once a
  minute. Use it when the server can't reach n8n.
- **Smithy** creates and reads posts, replies, creates tasks, sets their
  status, and lists recent events. To attach files, name the input's
  binary fields in **Files From**. An **Idempotency Key** makes a retry
  safe: the same key within a day doesn't post twice.

Events: new post, new reply, new task, task done, post resolved, reaction
added, form answered, list item added or changed.

What n8n writes is shown as "via" the token's name. It doesn't start the
same token's triggers, so a workflow can't set itself off. Encrypted
workspaces are never sent.

## Compatibility

Tested with n8n on Node.js 24.

## Licence

MIT
