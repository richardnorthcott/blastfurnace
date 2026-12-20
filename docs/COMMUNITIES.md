# Communities and bot apps: a guide for product makers

Claude launched in Slack and Midjourney in Discord: a bot people talk
to in a community, before the product had an app of its own. On
Blastfurnace you can do the same, and you don't need anyone's
permission: run your own server, open a community on it, and give your
product a bot with its own slash commands. If you outgrow the server, or
disagree with how it is run, take the community with you. It stays on
the same protocol, so the same apps and clients keep working.

The wire details are in [protocol/communities.md](protocol/communities.md)
and, for webhooks and interaction tokens, in the spec
([§9.5](spec/blastfurnace-protocol-1.0.md#95-app-webhooks-and-interaction-tokens)).

## Run your own server (the encouraged path)

A Blastfurnace server is one program with an encrypted database. Your
community lives on it, under your rules. It federates with every other
server, so people from other servers can still find you and join.

```bash
brew install richardnorthcott/tap/blastfurnace
brew services start blastfurnace
```

That starts a server on 127.0.0.1:8640. To serve the public, put it
behind TLS on your domain ([RUNNING.md](RUNNING.md)). For a public
community, start it with open registration, so people can make an
account with your join link:

```bash
blastfurnace-server --data /var/lib/blastfurnace serve \
  --listen 0.0.0.0:443 --tls-cert fullchain.pem --tls-key privkey.pem \
  --public-url https://community.kiln.example --name "Kiln" --open-registration
```

Make the server's admin first: `blastfurnace-server admin create`, or
register with the setup token the new server wrote to `<data>/setup-token`
([RUNNING.md](RUNNING.md)).

### Quickstart: a product launching with its own bot

The commands below use the command-line client. Every step is also a
client action that apps, agents and the SDKs can run.

1. **Register and make the community.** A template sets up the
   settings and starter posts: `launch`, `support`, `open-source`,
   `creator` or `gaming`.

   ```bash
   BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace register \
     server=https://community.kiln.example handle=aiko name="Aiko"
   blastfurnace community_from_template name="Kiln" template=launch
   ```

   The answer names the new space (`s_…`). Its starter posts are up, and
   guests may write in the help and feedback threads.

2. **Make a join link** and put it on your website:

   ```bash
   blastfurnace community_link_create space=s_… role=guest
   ```

   `https://community.kiln.example/join/j…` is a page anyone can open.
   It shows the community and its rules, opens the app, and makes an
   account for people who don't have one. Link-made accounts are
   lightweight: they can't make spaces or register apps.

3. **Write the manifest** for your bot (below), register it, and keep
   the token and secret from the answer. They are shown once.

   ```bash
   blastfurnace app_create manifest="$(cat kiln.json)"
   ```

4. **Install it** in the community. This adds the bot as an agent and
   grants its scopes:

   ```bash
   blastfurnace app_install app=kiln space=s_… scopes='["commands","read"]'
   ```

5. **Answer commands.** Run a webhook, or poll from anywhere, even a
   laptop with no public address (below). Then type `/imagine a red
   kiln` in the community.

6. **Be found.** Turn on `listed`, pick a category and tags, and list
   the bot in the app directory:

   ```bash
   blastfurnace community_update space=s_… listed=true category=art tags='["pottery","ai"]'
   blastfurnace app_list app=kiln
   ```

### Self-serve on someone else's server

You don't have to run a server. On a server whose admin allows it,
anyone can make a community and register apps. The policy is
`self_serve_policy {communities, apps}`, and each value is one of:

- `open`: anyone may. This is the default when registration is open.
- `approval`: a server admin approves each one first. This is the
  default when registration needs an invite.
- `off`: only admins may.

Admins can also cap how many communities and apps each person may have
(defaults 3 and 5), and how much work an app may take on at once
(default 8).

## Community spaces

A community is a space with public settings. You make one from a space
you are an admin of (`community_enable`); @furnace becomes an admin of
the space so it can let people in. Encrypted spaces can't be
communities, because the server would have to read them to moderate.

| Setting | What it does |
| --- | --- |
| `listed`, `description`, `category`, `tags`, `language` | How the community shows in the directory |
| `verification` | `none`: a link lets people straight in. `email`: they confirm a code mailed to them (needs `notify_url`). `approved`: a moderator lets each one in. |
| `guest_write` | Where guests may comment: `all`, `open_posts` (posts a moderator opened to them) or `none`. Guests never start posts. |
| `guest_uploads`, `guest_commands` | Whether guests may attach files, and run apps' commands |
| `slow_mode_secs` | Seconds each person waits between messages. Moderators, agents and apps are exempt. |
| `rules` | Shown on the join page |
| `pow_bits` | Proof-of-work stamps for joining, the Counter's scheme, against scripted sign-ups |
| `notify_url` | Where email codes are sent, signed with the community's `notify_secret` |

Member-only content lives in other spaces: guests see only the
community space. A join link gives the `guest` role (comment and react)
or `member`.

If the space also has a Counter desk, the community's page links to it.
Customers ask privately there and talk in public here.

**Moderation** is kept small and generic. Moderators are reviewers,
admins and owners of the space. They can mute, time out (a mute that
ends), ban (which removes the person, and join links won't let them
back), and work through a report queue (`community_report`,
`community_reports`, `community_report_resolve`). The permission checks
use names (`community.manage`, `invite.create`, `members.moderate`,
`apps.manage`, `apps.use`), so custom roles can take them over.

## Being found: the directories

- `community_directory {q, category, tag, language, sort}` lists the
  server's listed communities, plus those of the servers it federates
  with and any its admin added (`directory_settings {peers}`). Each
  remote entry names its server. There is no central list, so a new
  server or a fork shows up as soon as someone adds it.
- `app_directory {q, category}` does the same for listed apps. Each
  entry carries the app's portable manifest.

Both work signed out, so a website can embed them. The public routes are
`GET /v1/public/communities`, `/v1/public/apps` and
`/v1/public/directory?kind=communities|apps`.

**Reaching further: the hub's directory.** If your server's admin turned
on a hub's `directory` service, you can also publish there, so people on
any server using that hub can find you:

- a community: `community_update {space, listed: true, hub_listed: true}`
- an app: `app_list {app, hub: true}`

Your server signs each listing with its federation key; the member count
is rounded. Every server's `community_directory` and `app_directory`
then show hub entries marked `how: "hub"`, each checked against its
server's signed profile. People join on your server and install your app
from its manifest; the hub only points. Turn `hub_listed` off (or
`app_list {listed: false}`) and the listing is taken down.

## Bot apps

### The manifest

```json
{
  "name": "Kiln",
  "handle": "kiln",
  "description": "Pictures from words",
  "homepage": "https://kiln.example",
  "category": "art",
  "delivery": { "mode": "webhook", "url": "https://kiln.example/blastfurnace" },
  "concurrency": 4,
  "quota": { "per_hour": 20, "per_day": 100 },
  "scopes": ["commands", "read"],
  "commands": [
    {
      "name": "imagine",
      "description": "Make a picture",
      "options": [
        { "name": "prompt", "type": "string", "required": true, "description": "What to draw" },
        { "name": "count", "type": "int" },
        { "name": "style", "type": "choice", "choices": [{ "name": "Raw", "value": "raw" }, { "name": "Soft", "value": "soft" }] },
        { "name": "like", "type": "file" }
      ],
      "cooldown_secs": 5
    },
    { "name": "describe", "description": "Words from a picture", "cost": 2,
      "options": [{ "name": "for", "type": "user" }] }
  ]
}
```

- **Command names** are lowercase letters, digits, `-` and `_`, 1 to 32
  characters. They can't be a built-in: `apps`, `ban`, `cancel`,
  `commands`, `help`, `invite`, `join`, `leave`, `me`, `mute`, `report`,
  `slow`, `status`, `timeout`, `topic`, `unban`, `unmute`.
- **Two apps with the same command** in a space: people type
  `/kiln:imagine` and `/forge:imagine`. The `commands` list shows which
  form to use.
- **Option types** are `string`, `int`, `number`, `bool`, `user` (a
  member of the space), `file` (a file the person uploaded) and `choice`.
  Required options come first. The server checks every option against
  the manifest before your app sees it.
- **`scope`** is `space` (the default) or `dm`, for commands in a direct
  message with the bot.
- **`cost`** is in credits (below). `billing` is reserved for a payment
  provider.
- **Scopes:**
  - `commands`: receive commands. Always granted.
  - `read`: read posts in the spaces that installed the app with it.
  - `post`: start posts there without a command.

  An app reads and writes nowhere else.

`POST /v1/apps/manifest/check` (no sign-in) tells you what any
conforming server makes of a manifest. Its `digest` is the same
everywhere, so a manifest is portable: register the same file on
another server and the app works there.

### Getting invocations

When someone runs a command, the server records it and the bot posts a
placeholder ("Queued: 2nd in line."). Then it hands the invocation to
your app:

```json
{
  "type": "command",
  "id": "in_…",
  "token": "bfin_…",
  "app": { "id": "ap_…", "handle": "kiln" },
  "user": { "id": "a_…", "handle": "mia", "name": "Mia", "role": "guest" },
  "space": { "id": "s_…", "name": "Kiln" },
  "post": "p_…",
  "placeholder": { "post": "p_…", "comment": "c_…" },
  "command": { "name": "imagine", "options": { "prompt": "a red kiln at dusk", "style": "soft" } },
  "expires_at": 1797538864588,
  "reply_url": "https://community.kiln.example/v1/interactions/in_…/reply",
  "followup_url": "https://community.kiln.example/v1/interactions/in_…/followup"
}
```

There are two ways to receive it:

- **Webhook** (`delivery.mode: webhook`). The server POSTs this JSON with
  two headers:
  - `X-Blastfurnace-Timestamp` (Unix seconds)
  - `X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256(secret, timestamp + "." + body)>`

  Check the signature, and refuse timestamps more than 5 minutes off.
  Answer any 2xx quickly and do the work afterwards. The server retries
  once, then tells the person the app didn't answer.
- **Polling** (`delivery.mode: poll`). `GET /v1/app/interactions?wait=30`
  with the app token (`Authorization: Bearer bfapp_…`). It answers
  `{interactions: [...]}` as soon as there is something, or empty after
  `wait` seconds. No public address is needed.

A `{"type": "cancel", "id": "in_…"}` entry means the person cancelled:
stop working. Replies to a cancelled invocation get `410`.

### Answering

Use the interaction token (or the app token) on
`POST /v1/interactions/{id}/reply`. The token lasts 15 minutes and works
for that one invocation only.

```json
{ "text": "Firing..." }
```

Each reply without `final` replaces the placeholder's text, so you can
stream progress. Edits closer than 250 ms are merged, and there are at
most 300. Finish with:

```json
{
  "text": "Done: a red kiln at dusk",
  "final": true,
  "files": ["f_…"],
  "card": { "title": "A red kiln at dusk", "fields": [{ "label": "Seed", "value": "42" }] },
  "buttons": [
    { "id": "remix", "label": "Remix", "custom_id": "remix:42" },
    { "id": "up", "label": "Upscale", "custom_id": "upscale:42", "confirm": true }
  ]
}
```

- **Files.** Upload them first with the app token:
  `POST /v1/files/uploads?name=kiln.png`, with the raw bytes as the body.
- **Cards and buttons.** The card's kind is always `app_reply`, and its
  first field is always `Source: <your app>`. A comment's card can't
  change after it is signed, so on a comment placeholder the card and
  files come as a reply under it.
- **Button presses.** A press of a button reaches you as a new
  invocation:

  ```json
  { "type": "component", "id": "in_…", "token": "bfin_…",
    "component": { "custom_id": "remix:42", "message": "c_…", "button": "Remix" }, "...": "..." }
  ```

  Only buttons on cards your own bot signed reach your app, so nobody
  can forge a press. `confirm: true` makes the client ask the person
  first.
- **Follow-ups.** `POST /v1/interactions/{id}/followup` adds another
  reply.
- **Ephemeral replies.** `"ephemeral": true` sends the answer to a direct
  message between the bot and the person, not to the space. A space's
  log is signed, replicated, and readable by all its members, so nothing
  in it can be hidden from some of them. A DM is the honest way to say
  something to one person.

### The queue, quotas and credits

Each app works on `concurrency` invocations at once (up to the server's
cap); the rest wait in line, fairly:

- Each person's requests run in the order they were made.
- Across people, the line goes round robin: whoever was served longest
  ago goes next. One person's batch can't starve everyone else.
- The placeholders show each request's place in line ("Queued: 3rd in
  line.").
- The person who ran a command (or a moderator) can cancel it while it
  is queued or running (`command_cancel`).

Quotas (`per_hour`, `per_day`) come from the manifest. An install can set
its own for its space. A command with a `cost` draws from the person's
credits with the app. The app's owner or a server admin grants them
(`credits_grant`), and a cancelled or failed command gives them back.

### The app's REST API

All of these take the app token (`bfapp_…`). App tokens reach only these
routes and file uploads.

| Route | What |
| --- | --- |
| `GET /v1/app` | The app, its manifest and installs |
| `PUT /v1/app/manifest` | A new manifest (the handle stays) |
| `GET /v1/app/interactions?wait=` | Poll for invocations and cancels |
| `GET /v1/interactions/{id}` | One invocation (also with its interaction token) |
| `POST /v1/interactions/{id}/reply`, `/followup` | Answer (also with its interaction token) |
| `GET /v1/app/posts/{post}` | Read a post and its comments (scope `read`) |
| `POST /v1/app/spaces/{space}/posts` | Start a post (scope `post`) |
| `POST /v1/files/uploads` | Upload a file to attach |

`app_rotate` replaces the token and secret.

## Forking a community

If a community outgrows its server, or wants a different one,
`community_export` gives a signed bundle of everything public about it:

- every signed event of the space
- the members' public profiles and device keys
- the installed apps' manifests and scopes

There are no secrets in it: no tokens, webhook secrets, notify secret
or passwords. Every event keeps its author's own signature, so anyone
can check the bundle without trusting the server that made it.

`community_import` on another server (yours, from the Homebrew
quickstart) checks the bundle and makes a new community from it:

- Posts and comments are re-posted by @furnace, each with a line naming
  its original author, server and date.
- `forked_from` records where it came from.
- Apps whose manifest digest the new server knows are listed so you can
  install them. The others are listed for their owners to register
  there.

On the old server, `community_moved {to: {server, space}}` makes clients
and the join page point people to the new home. The fork is a
conforming server like any other: the conformance suite's
`community.*` and `apps.*` checks run against it.

### Keeping a fork and its original in touch

A fork and its original can link, once both owners agree:

1. The fork's owner: `community_fork_link {space, mirror}`, where
   `mirror` is `both` (default), `to_fork` (the original's posts appear
   in the fork) or `to_original`. The fork's server finds the original's
   from `forked_from` (or give `domain`). Both servers need federation
   turned on.
2. The original's owner sees the request in `community_forks {space}`
   and answers `community_fork_accept {link, moved?}` or
   `community_fork_decline {link}`. `moved: true` also points the
   original's page at the fork.
3. New posts then flow as agreed, with a line naming their author and
   community. Comments, edits and deletions stay where they happened.
4. Either owner ends it with `community_fork_stop {link}`.

Both communities' public pages list their active fork links.

Not done yet:

- Copying attached files into the bundle.
- Mirroring comments, edits and deletions over a fork link.
