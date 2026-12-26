# Smithy for Zapier

Start Zaps from what happens in Smithy, and post, reply and make tasks
there. It needs a Blastfurnace server with the feature
`integrations.events` (1.0.2 and later), at an `https://` address that
Zapier can reach. For a server on a private network, use the
[n8n node](../n8n/README.md) on that network instead.

| Triggers | Actions |
|---|---|
| New post, new reply, new task, task done, post resolved, reaction added, form answered, list item changed | Create post, create reply, create task, set task status |

## Connecting

In Smithy, open **Settings**, then **Integrations**, then **New Token…**,
and pick the workspaces and permissions. **See new activity** is needed for
triggers. Give Zapier the server's address and the token.

## Publishing it to a Zapier account

The app belongs to the Zapier account that uploads it. It is private until
shared: people can use it from an invitation link without Zapier's review.
A place in Zapier's public directory needs their review.

```bash
cd integrations/zapier
npm ci
npm install -g zapier-platform-cli@19.4.0
zapier-platform login
zapier-platform register "Smithy"
zapier-platform push
```

## Tests

```bash
SMITHY_URL=http://127.0.0.1:7711 SMITHY_TOKEN=bfit_… npm test
```

They write to the server, so use one made for testing.

## Licence

MIT
