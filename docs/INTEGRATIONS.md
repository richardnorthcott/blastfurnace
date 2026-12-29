# Writing into Blastfurnace from another app

A guide for app makers: how a mail client, a monitor or a script puts
posts, comments, tasks and files into a Blastfurnace server. Butter, the
mail app, is the example throughout. The exact rules are in
[protocol/integrations.md](protocol/integrations.md#integrations-integrations-restwrites-space_hooks)
and the [specification](spec/blastfurnace-protocol-1.0.md) (§8.9, §9.3).

Blastfurnace's own apps sign every event with a device key. Your app
doesn't have to: with any of the ways below the server holds a key for
your app, as a device of the person's account, and signs for it. What
your app writes is checked exactly like what the person types
(membership, roles, the secret filter, card and attachment rules), and
apps show it as "via Butter".

## 1. Find out what the server offers

```
GET /.well-known/blastfurnace
```

`features` is an object of feature name to version, not a list. Look for:

| Feature | Means |
|---|---|
| `mcp.remote` | OAuth sign-in and `/mcp` |
| `integrations` | integration tokens (`bfit_…`) |
| `rest.writes` | the REST writes below |
| `files.attachments` ≥ 1 | uploads in pieces; ≥ 2: also in one request, and with integration and connector tokens |
| `mail.asks` | emails asked for on posts, for a mail app |
| `integrations.events` | a token can hear what happens, at an address or by asking |
| `space_hooks` | incoming hooks per space |
| `space_hooks.dash0` | a hook that takes Dash0 alerts |
| `space_hooks.frontierstack` | a hook that takes FrontierStack alerts, one post per problem from several Macs |
| `cards.links` | app links in card fields; `link_schemes` lists the allowed schemes |

## 2. Sign in

**Option A: OAuth, as a connector** (what Butter does today). Register
with `POST /oauth/register` (an `https` or `http://127.0.0.1:<port>`
redirect; custom schemes such as `butter://` are refused), send the person
to `/oauth/authorize` (PKCE S256; `resource=<server>/mcp?space=<id>` for
one space), trade the code at `/oauth/token`. Access tokens last an hour,
refresh tokens 60 days and turn over on every refresh. The access token
works for `/mcp`, the REST writes and uploads. Good for a desktop app the
person uses; it needs a browser now and then.

**Option B: an integration token.** The person makes one in a
Blastfurnace app (Settings ▸ Integrations, or `integration_token_create
{name: "Butter", spaces: ["s_…"], scopes: ["post", "comment", "task",
"upload"], expires?}`) and pastes it into your app. It doesn't expire
unless asked to, so it suits rules running unattended on a server or a
headless Mac. Keep it like a password (the Keychain, not iCloud
Keychain). Ask for the smallest scopes you need; `read` is only needed to
read posts back. `GET /v1/integration` tells you the token's spaces (with
names, for a space picker) and scopes. A `401` means it was revoked or
expired: ask the person for a new one.

Space admins may allow only admins to make tokens for their space, and
may revoke any token naming it; tell the person when a write is `403`.

## 3. Upload files

Send each file before the post that carries it.

```
POST /v1/files/uploads?name=invoice.pdf&mime=application/pdf&sha256=<hex>
Authorization: Bearer <token>
<the bytes>
→ {"file": {"id": "f_…", "name": "invoice.pdf", "mime": "application/pdf", "size": 48211, "sha256": "…"},
   "url": "https://bf.example.com/v1/files/f_…"}
```

That is one request, for a file under the server's request limit (4 MB
unless the admin changed it). Larger files, or servers with
`files.attachments` 1, go in pieces: `POST /v1/files/uploads` with the
first piece → `{upload: "fu_…"}`, `POST /v1/files/uploads/{id}?offset=N`
for each next one, then `POST /v1/files/uploads/{id}/finish {sha256, name,
mime?}` → `{file}`. Pieces of 900 KiB stay under every limit. A file
nobody attaches is deleted after a day. HTML, SVG and XML that claim to be
something else are refused.

## 4. Post, comment, add tasks

With an integration token or a connector's access token:

```
POST /v1/spaces/s_…/posts
{"title": "Invoice from Kim", "type": "request", "files": ["f_…"],
 "body": "From Kim, 14 Dec.\n\n[Open in Butter](butter://message/12?mid=%3Cabc%40x%3E)",
 "card": {"kind": "mail", "title": "Invoice 41", "fields": [
   {"label": "From", "value": "Kim <kim@example.com>"},
   {"label": "Open in Butter", "value": "butter://message/12?mid=%3Cabc%40x%3E"}]}}
→ {"post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter", "files": […]}

POST /v1/posts/p_…/comments   {"body": "Kim wrote again", "files": ["f_…"]}
POST /v1/posts/p_…/tasks      {"title": "Pay Kim", "owner": "aiko", "due": 1797800000000}
POST /v1/spaces/s_…/tasks     {"title": "Renew the domain", "body": "From Butter", "due": 1797800000000}
```

- `type`: discussion (default), question, decision, announcement,
  incident, request, change, release or idea.
- `owner` is a handle (no `@`) or account id; `due` is milliseconds since
  1970.
- A task always has a post. `POST /v1/spaces/{id}/tasks` makes a
  `request` post for it in the same call and answers both ids, so you
  don't need two requests.
- `files` are ids you uploaded with the same account and haven't
  attached yet.
- A card's buttons may only run a short list of actions, and its field
  links may not be `javascript:`, `data:`, `file:` and the like. Apps
  open `http(s)` links and the schemes in `link_schemes` (`butter`,
  `mailto` and `blastfurnace` unless the admin changed it); they ask the
  person before opening others. Put your app's link in a card field or a
  Markdown link in the body.
- Errors are JSON `{"error": "…"}`: `400` invalid, `401` token dead, `403`
  wrong space or scope (or the person can't write there), `404` no such
  post, `429` slow down (60 writes a minute per token; see `Retry-After`).

Over `/mcp` the same is `tools/call` with `post`, `comment` or `task`
(`task {space, title}` without a post works there too), and `files:
["f_…"]` attaches uploaded files. A path in `files` is refused: it would
name a file on the server.

## 5. Incoming hooks (no token in your app)

For a system that only sends, a space admin makes a hook
(`space_hook_create {space, name: "Butter rules", kind: post|comment|card}`)
and gives you its URL and secret. Sign each delivery:

```
POST https://bf.example.com/v1/space-hooks/sh_…
X-Blastfurnace-Timestamp: 1797529909
X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256(secret, timestamp + "." + body)>

{"title": "Contract from Kim", "body": "Please sign by Friday.",
 "fields": [{"label": "From", "value": "Kim"}],
 "links": [{"label": "Open in Butter", "url": "butter://message/7"}],
 "due": 1797800000000, "owner": "aiko"}
```

Use the current time; a timestamp more than 5 minutes off is refused, and
so is the same delivery twice. A `comment` hook needs `thread` (a post id
in the space). Hooks can't add buttons, and their links must be `http(s)`
or an allowed scheme. What a hook posts carries a `space_hook` card naming
it, and agents read it as text from outside.

For alerts from Dash0, make the hook with `kind: dash0` and give Dash0 its
URL and an `Authorization: Bearer <secret>` header
([details](protocol/integrations.md#dash0-alerts-space_hooksdash0)).
For FrontierStack's, use `kind: frontierstack` in the same way
([details](protocol/integrations.md#frontierstack-alerts-space_hooksfrontierstack)).

## For a mail app: emails asked for on posts

Where `features` has `mail.asks`, a person can ask on a post for an email
from their own mail app. With the `mail` scope (or a connector sign-in that
may act outside), read them about once a minute with `GET
/v1/integration/mail?device=<your id for this computer>&by=<its name>` and
report each with `POST /v1/integration/mail/{id}`. Make a draft at once if
you like, but send only after the person says so in your app, whoever wrote
it. Details in [protocol/mail.md](protocol/mail.md).

## Hearing what happens in Blastfurnace

With the `events` scope, an integration token is told of new posts,
replies, tasks, finished tasks and more in its spaces. Subscribe an
address:

```
POST /v1/integration/subscriptions
{"url": "https://app.example.com/hook", "events": ["post", "task_done"]}
```

The answer has a `secret`, once. Every delivery is signed with it, the
same way as an incoming hook in section 5: check the signature and the
time before you trust one. If the server can't reach your app, ask
instead with `GET /v1/integration/events?after=<next>`. Your app isn't
told of what it wrote itself. Events, fields and retries:
[protocol/integrations.md](protocol/integrations.md#hearing-what-happens-integrationsevents).

**n8n and Zapier.** Ready-made connections built on this are in
[integrations/](../integrations/README.md). n8n on a private network needs
its address in the admin setting `outbound_lan_allow`, or the polling
trigger. Zapier needs a server with a public `https://` address.

## Shown as "via" your app

Everything your app writes, with a token, a connector or a hook, is
signed by a device the server holds for it. Blastfurnace's apps and
views mark those posts and comments with

```json
"via": {"kind": "integration", "name": "Butter"}
```

(`kind` is `connector`, `integration` or `space_hook`; `name` is the
token's, the connector's app or the hook's name) next to the author, in
the feed, the post, each comment and search. What the person writes from
their own app has no `via`, so the two are easy to tell apart. Pick a
name people recognise: it's what they see.

## 6. Opening Blastfurnace from your app

`blastfurnace://post/<id>` opens a post (the writes answer it as `link`).
`blastfurnace://compose?space=<id>&title=…&body=…` asks a Blastfurnace app
to open a filled-in new post for the person to finish; nothing is posted
from the URL alone. Percent-encode the values; add `server=` when the
person may use several servers.

## Your own iMessage, through your Mac

`blastfurnace imessage` brings one person's own iMessage conversations
into Blastfurnace, both ways. It runs on the Mac where Messages is signed
in, as that person:

    blastfurnace imessage list=true                 # the chats Messages has
    blastfurnace imessage chats=+819012345678,kim@example.com since_days=7
    blastfurnace imessage once=true send=false      # one pass, copy only

It reads `~/Library/Messages/chat.db` (give Full Disk Access to the app
that runs it) and keeps a secret space, "iMessage", that only its owner
is in. Each conversation is a post and each message a comment, its words
quoted so nothing in them calls anyone; pictures and files come along.
What the owner writes on one of those posts, in any app, is sent from
Messages to that conversation, with its files (not programs or scripts).

It never starts a conversation, never sends to a chat Messages doesn't
already have, sends at most 20 a minute, and never shares the space. It
is for your own conversations: messaging customers is Apple Messages for
Business, which needs an Apple-approved provider. It runs outside the
Mac App Store (it needs Full Disk Access and AppleScript), so App Store
apps can't include it. Its state is `imessage.json` in the Blastfurnace
folder, readable only by you.

## For Butter: what changed from the proposal in SMITHY.md

| Butter proposed | Blastfurnace has | What Butter should do |
|---|---|---|
| `"features": ["uploads"]` | `features` is an object; `files.attachments: 2` | Check `features["files.attachments"] >= 2` (or `>= 1` and send pieces) |
| `POST /v1/uploads?space=&name=` → `{id, url}` | `POST /v1/files/uploads?name=&mime=&sha256=` → `{file: {id, …}, url}`; no space (a file belongs to a space once attached) | Use the new path; read `file.id`; `space=` is ignored |
| a post/comment field linking files | `files: ["f_…"]` on the REST writes and on `/mcp` `post`/`comment` | Send ids |
| Settings ▸ Integrations ▸ New token (`bfit_…`, post/comment/task) | as proposed, plus `upload` and `read` scopes, expiry, admin-only per space | Ask for `upload` too when sending attachments |
| `POST /v1/spaces/{id}/posts`, `/v1/posts/{id}/comments`, `/v1/posts/{id}/tasks` | as proposed; answers carry `link` and `via` | Same shapes; `type` not `post_type` |
| An incoming webhook per space taking a card | space hooks: HMAC over timestamp and body, 5-minute window, no buttons; they write as the admin who made them, via the hook, not as @furnace | Butter can stay a token client; hooks suit Syrup-side rules that can't hold a token |
| Card fields that link `butter://` | Field values that are a single URI are links; `butter:` is allowed by default; unknown schemes ask first | Put the `butter://` URL as a field value (label "Open in Butter") |
| `blastfurnace://compose?…` | Documented as a client convention; the Smithy app implements it | Use it as specified in [protocol/local-tools.md](protocol/local-tools.md) |
| Standalone tasks | `POST /v1/spaces/{id}/tasks` (or `task {space, title}` over `/mcp`) makes the request post and task in one call | Drop the separate post call |
