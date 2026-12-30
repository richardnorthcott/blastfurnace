# Communities and bot apps

Community spaces, directories, templates and bot apps.
Part of the [protocol reference](README.md).

## Communities and bot apps (`community`, `community.directory`, `community.templates`, `apps`, `apps.commands`, `apps.mentions`, `apps.queue`)

Public community spaces that people join by link, and bot apps whose
owners define their own slash commands. [docs/COMMUNITIES.md](../COMMUNITIES.md)
is the guide for product makers. The app webhook and interaction token
rules are normative in the spec ([§9.5](../spec/blastfurnace-protocol-1.0.md#95-app-webhooks-and-interaction-tokens)),
and the `app_action` card action is in [§5.13](../spec/blastfurnace-protocol-1.0.md#513-cards).
There are no new ops and no engine migration. Joining, moderation and
installs become ordinary `member_set`, `member_remove` and `delete`
events. The guest rules are host checks, so older replicas still verify
everything.

### Self-serve

`GET/PUT /v1/admin/self-serve` (server admins; client action
`self_serve_policy`) holds:

- `communities` and `apps`: each `open`, `approval` or `off`. The default
  is `open` when registration is open, else `approval`.
- `communities_per_account` (default 3) and `apps_per_account` (default 5).
- `max_concurrency` (default 8), the most work any app may take on at
  once.

Under `approval`, a new community or app waits for
`POST /v1/community/{space}/approve` or `POST /v1/apps/{id}/approve`.
Accounts made by a join link can't make spaces (other than direct
messages) or register apps.

### Communities

| Route | Body | Who | Answer |
| --- | --- | --- | --- |
| `POST /v1/community/{space}/enable` | settings | space admins (the client first adds @furnace as an admin) | the community, with `notify_secret` once |
| `GET`/`PUT /v1/community/{space}` | settings | members / space admins | `{space, name, topic, state, listed, description, rules, verification, category, tags, language, members, key, server, role, counter?, pow_bits?, forked_from?, moved_to?}`; moderators also get `settings`, `owner`, `open_posts` |
| `POST`/`GET /v1/community/{space}/links` | `{role: guest\|member, expires?, max_uses?}` | space admins (`invite.create`) | `{code, url, space, role, expires_at, max_uses, uses}` |
| `DELETE /v1/community/links/{code}` | | space admins | |
| `POST /v1/community/join` | `{code, email?, stamp?, nonce?}` | any account | `{space, state: member\|waiting_approval\|verify_email, role}` |
| `POST /v1/community/{space}/verify` | `{code}` | the joiner | as join |
| `GET /v1/community/{space}/waiting`, `POST /v1/community/waiting/{id}` `{accept}` | | moderators | |
| `POST /v1/community/{space}/moderate` | `{handle, do: mute\|timeout\|ban\|unmute\|unban, minutes?, reason?}` | moderators (`members.moderate`) | signs a `moderate` event through @furnace (a mute is a 366-day timeout; a ban lasts until lifted, so takes no `minutes`) |
| `GET /v1/community/{space}/moderation` | | moderators | `{moderation: [{account, kind: mute\|ban, until, reason, by, at}], slow_mode}`, from the space's `moderate` events |
| `POST /v1/community/reports` | `{target, reason?}` | members | `{report}` |
| `GET /v1/community/{space}/reports?state=`, `POST /v1/community/reports/{id}` `{do: dismiss\|delete\|mute\|timeout\|ban}` | | moderators | |
| `POST /v1/community/posts/{post}/open` | `{open}` | moderators | posts guests may comment on under `open_posts` |
| `POST /v1/community/{space}/export` | | space admins | `{bundle, digest, sig}` |
| `POST /v1/community/import` | the export | any account (self-serve policy) | `{space, posts, comments, forked_from, apps}` |
| `POST /v1/community/{space}/moved` | `{to: {server, space?, url?, note?} \| null}` | owners | |
| `GET /v1/community/{space}/forks` | | members | `{space, forked_from, moved_to, links}` (Federation, Fork links) |
| `POST /v1/community/{space}/forks` | `{mirror?, domain?}` | owners of a fork | the new fork link |
| `POST /v1/community/forks/{link}` | `{do: accept\|decline\|stop, mirror?, moved?}` | owners | the link |
| `GET /v1/public/join/{code}`, `GET /v1/public/join/{code}/stamp`, `GET /join/{code}` | | anyone | the link's community, a proof-of-work challenge, the HTML join page |

These are the settings:

- `listed`, `description`, `category` (one of `art`, `business`,
  `education`, `entertainment`, `gaming`, `music`, `open-source`,
  `other`, `science`, `software`, `sports`, `support`), `tags` (up to 5),
  `language`
- `hub_listed`: a `listed` community is also published to the hub's
  directory, when the server uses one (Hub, Listings)
- `verification`: `none`, `email` or `approved`
- `slow_mode_secs` (at most 21600)
- `guest_write`: `all`, `open_posts` or `none`
- `guest_uploads`, `guest_commands`
- `rules`
- `notify_url`
- `pow_bits` (0 to 24)

A join link's code also works as a registration invite
(`/v1/register {invite: code}`). That account is a lightweight one.

Email verification POSTs
`{type: "verify_email", community, space, email, code, request}` to
`notify_url`. It is signed like a space hook with the community's
`notify_secret`.

**What hosts refuse.** These checks run on every event a host takes:

- While a person is muted, timed out or banned in a community, their
  writes in its space are refused.
- Writes faster than `slow_mode_secs` are refused for everyone below
  reviewer, except agents.
- Guests are refused:
  - comments where `guest_write` doesn't allow them;
  - attachments without `guest_uploads`;
  - more than 20 writes a minute.
- Link-made accounts may create only direct-message spaces.

A ban also removes the person (@furnace signs the `member_remove`), and
links won't let them back.

**Permissions** are checked by name, so custom roles can map onto them
later:

- `community.manage` and `invite.create`: space admins
- `members.moderate`: reviewers and up, and server admins
- `apps.manage`: space admins
- `apps.use`: members, and guests when `guest_commands` allows

**Bundles.** A bundle is
`{format: "blastfurnace.community-bundle", version: 1, exported_at, server, key, community, entries, members, devices, apps}`:

- `entries`: the space's signed events, as sent
- `members`: public profiles and roles
- `devices`: public device keys
- `apps`: installed apps' `{manifest, digest, scopes, quota}`

`digest` is the SHA-256 of the bundle's canonical JSON. `sig` is
@furnace's signature over that canonical JSON, with context
`blastfurnace-community-bundle-v1`. An importer MUST check `sig` and every entry's signature against
the bundled device keys. Bundles carry no tokens, secrets or passwords.

### Directories and templates

Anyone may read these, with no sign-in:

- `GET /v1/public/communities?q=&category=&tag=&language=&sort=members|new|name&limit=`
  answers `{communities, categories}`: the server's listed, live
  communities. Each has a `join_url` when an unlimited, unexpiring link
  exists.
- `GET /v1/public/communities/{space}` answers one of them, in the same
  shape; a community that isn't listed and live is 404.
- `GET /v1/public/apps?q=&category=&sort=installs|new|name` answers
  `{apps}`: listed apps, each with its `manifest`, `digest`, `commands`,
  `scopes` and `installs`. An app owner lists an app with
  `PUT /v1/apps/{id}/listed {listed, hub?}` (`hub: true` also publishes
  it to the hub's directory).
- `GET /v1/public/directory?kind=communities|apps&…` adds other servers'
  entries to this server's:
  - Which servers: federation peers (unless
    `/v1/admin/directory {federated: false}`), plus `peers` the admin
    lists.
  - Each server is asked with the same filters, with a 4 s timeout and a
    1 MB cap, and answers are cached for 5 minutes.
  - Each remote entry is cut down to plain fields, marked
    `remote: true`, and names its `server`.
  - A `join_url` is kept only when it is on that server.
  - With the hub's `directory` service on, the hub's listings too
    (Hub, Listings below), marked `how: "hub"`; local entries are
    `how: "here"`, peers' `how: "peer"`. `hub=false` skips the hub.
  - Answers `{communities|apps, servers: [{server, count}], categories}`.
- `GET /v1/public/community-templates` answers `{templates}`.
  `POST /v1/community/templates/check {template}` checks one, and
  `GET /v1/community/{space}/template` (space admins) makes one from a
  community.
  - A template is
    `{id, name, description, settings, posts: [{title, body, open}], apps: [{handle, digest, scopes, manifest}]}`.
  - A template never carries `notify_url`.
  - The client action `community_from_template` builds a community from
    one. It installs apps whose handle and digest match on this server.

### Apps

| Route | Body | Who | Answer |
| --- | --- | --- | --- |
| `POST /v1/apps` | `{manifest, team?}` | a person (self-serve policy) | `{app, token: "bfapp_…", secret}`, the token and secret once |
| `GET /v1/apps?all=`, `GET`/`PUT`/`DELETE /v1/apps/{id}` | `{manifest}` | owner (or team space admins) | |
| `POST /v1/apps/{id}/rotate` | | owner | `{token, secret}` |
| `POST /v1/apps/manifest/check` | `{manifest}` | anyone | `{ok, digest, handle, commands, manifest}` |
| `POST /v1/apps/{id}/installs` | `{space, scopes?, quota?}` | space admins (`apps.manage`), after the bot is a member | `{app, space, scopes, quota}` |
| `DELETE /v1/apps/{id}/installs/{space}` | | space admins or owner | the bot leaves |
| `GET /v1/spaces/{space}/apps` | | members | |
| `GET /v1/spaces/{space}/commands` | | members | `{builtins, commands: [{name, invoke, qualified, ambiguous, description, options, scope, cooldown_secs, cost, app}]}` |
| `POST /v1/apps/invoke` | `{space \| post, parent?, text}` or `{…, command, options, app?}` | `apps.use` | `{invocation, state, position?, placeholder: {post, comment}, …}` |
| `POST /v1/apps/press` | `{target, button}` | members | as invoke (`kind: component`) |
| `GET /v1/apps/invocations?space=`, `POST /v1/apps/invocations/{id}/cancel` | | the invoker (or moderators) | |
| `GET /v1/credits?app=`, `POST /v1/credits/grant` `{app, handle, amount, note?}` | | you / owner or server admins | |

The manifest is in [docs/COMMUNITIES.md](../COMMUNITIES.md#the-manifest).
Unknown members are ignored, so newer manifests still load.

`digest` is the SHA-256 hex of the manifest's canonical JSON
([§3](../spec/blastfurnace-protocol-1.0.md)), the same on every server.

`text` is parsed like the composer:

- `/name` or `/app:name`;
- then words up to the first `option:` are the first required string
  option;
- then `option:value` pairs, with `"quoted values"`.

The answers to a refused invocation:

| Status | Why |
| --- | --- |
| 400 | an option is wrong, or the command is ambiguous |
| 402 | not enough credits |
| 403 | the app isn't installed, or guests can't run commands |
| 429 | a cooldown, a quota, or 20 invocations a minute |

**The app's side** takes the app token (`bfapp_…`, or an interaction
token `bfin_…` where noted). App tokens reach only `/v1/app/…`,
`/v1/interactions/…` and the upload routes. Interaction tokens reach
only `/v1/interactions/{id}…`.

| Route | Answer |
| --- | --- |
| `GET /v1/app` | the app |
| `PUT /v1/app/manifest` | a new manifest |
| `GET /v1/app/interactions?wait=0..55` | `{interactions: [payload \| {type: "cancel", id}]}` |
| `GET /v1/interactions/{id}` (either token) | the payload, without the token |
| `POST /v1/interactions/{id}/reply` (either token) | `{text?, final?, files?, card?: {title, fields}, buttons?: [{id?, label, custom_id, confirm?}], ephemeral?}` → `{interaction, message, final}` |
| `POST /v1/interactions/{id}/followup` (either token) | the same, always a new reply |
| `GET /v1/app/posts/{post}` | scope `read` |
| `POST /v1/app/spaces/{space}/posts` `{title, body?, card?, buttons?, files?}` | scope `post`. With `at` or `in_minutes` it goes out later, with `repeat` (and `fill`) again and again, as in `schedule` and `schedule_repeat`; no files then (feature `scheduled.repeat`) |
| `GET /v1/app/scheduled`, `DELETE /v1/app/scheduled/{id}` | what of the app's waits or repeats, and ending one |

How replies behave:

- Non-final replies replace the placeholder's text. They are coalesced
  250 ms apart, with at most 300 edits.
- A final reply with a card, buttons or files edits a placeholder post's
  card. On a comment placeholder it adds a reply under it, because a
  comment's card is fixed once signed.
- Cards are `app_reply` (answers) or `app_card` (posts). The first field
  is `Source: <app name>`, set by the server. At most 5 buttons, each
  `{action: "app_action", params: {app, custom_id, confirm?}}`.
- Ephemeral replies go to a DM space between the bot and the person.
  There is no hidden event in a shared space, because every member
  replicates and verifies the whole log.

**Payload.** An invocation reaches the app as:

```json
{"type": "command|component|mention", "id", "token", "app": {"id", "handle"},
 "user": {"id", "handle", "name", "role"},
 "space": {"id", "name"}, "post", "parent",
 "placeholder": {"post", "comment"},
 "command": {"name", "options"}  | "component": {"custom_id", "message", "button"}
   | "mention": {"text", "message"},
 "expires_at", "created_at", "server", "reply_url", "followup_url"}
```

**Mentions (feature `apps.mentions`).** A manifest with
`"events": ["mention"]` also wakes the app when someone @mentions its
bot in a post or comment in a space it's installed in (quoted lines,
starting with `>`, name nobody), or writes in a direct message with it.
It gets an interaction of type `mention` with the words written
(`text`, at most 4000 characters) and the post or comment they came
from (`message`), answered like a command: the placeholder sits under
that post, in its thread. What a bot writes (its own answers or another
bot's) never wakes an app, so two agents can't wake each other in a
loop. The person's quotas with the app apply. This is how an agent on
another platform takes part: an app with no commands whose webhook
starts a run there (a Grok Bot routine, say) and whose answer comes
back over `reply_url`, or which reads and writes through the MCP
connector of the account that made it.

**Outside agents (feature `agents.outside`).** The same thing in one
step, for a space admin: `POST /v1/outside-agents` (`outside_agent_add`)
`{space, name, handle?, platform, wake?}` makes a bot app for an agent
on another platform (`platform`: `grokbot`, `mcp`, `webhook`, `email`
or `other`) with scopes `read` and `post` and the `mention` event, and
answers its row with its `token` (for the app REST API and MCP) and
webhook `secret`, shown once. `wake: {url}` wakes it by a signed webhook (an
https address that passes the server's outbound checks; required for
`webhook`). `wake.key` is the webhook's own key where it asks for one, as
Grok Bot's routine webhooks do: it is sent as `Authorization: Bearer
<key>` beside the signature, to that https address only, kept in the
server's encrypted database and never answered (rows say `has_key`).
Without a `url` it polls `GET /v1/app/interactions`. An `email`
agent gives `wake: {address}`. Where the server's policy asks for
approval of bot apps, it waits for a server admin (`waiting_approval`);
once approved, the admin's client adds its bot to the space as an agent
and installs the app (`outside_agents` by a space admin does this for
any not yet `joined`).

`GET /v1/outside-agents?space=` (`outside_agents`, members) lists them:
`{id, member, handle, name, space, platform, status, joined, status_at,
error, connected_by: {id, handle, name}, address, wake: {kind: webhook
| poll | email, url?, has_key?}}`, never the token or secret. `status` comes from
its latest wake: `waiting_approval`, `ready`, `waiting_reply` (woken,
not answered yet) or `failing` (the last wake failed or expired;
`error` says why). `PUT /v1/outside-agents/{id}` (`outside_agent_update`
`{agent, wake?, rotate_token?}`) changes how it is woken or gives it a
new token and secret, shown once; the old token stops at once. A `wake`
with the same `url` and no `key` keeps its key, another `url` drops it,
and `key: null` takes it away.
`DELETE /v1/outside-agents/{id}` (`outside_agent_remove`) removes it:
its bot leaves the space and its token stops. Space admins do all three.

At `/mcp` an outside agent's token (`Authorization: Bearer bfapp_…`, a
static header, no sign-in page) acts as the agent itself, only in the
space it was connected to, and only reads and posts (capabilities `read`
and `publish`, as its install's scopes say). It has one more tool,
`answer_mention {interaction, text, final?}`, which writes its answer to
what woke it where the placeholder stands, as `reply_url` does. Any other
app's token is refused there. A `grokbot` agent's webhook isn't told of
cancelled mentions, since each call to it starts a run.

**The queue.** The server keeps at most `concurrency` invocations
running for each app (and no more than the server's `max_concurrency`).
The rest wait:

- each person's requests are first come, first served;
- across people, round robin: whoever was served longest ago goes next.

Queued placeholders show "Queued: Nth in line." for the first 10, and
running ones show "Working on it…". An invocation that isn't answered
in 15 minutes expires. A webhook delivery that fails twice fails the
invocation. A cancelled, failed or expired invocation refunds its cost.

**Billing.** A command's `cost` is held from the person's credits with
the app (the `srv_app_credits` ledger), behind a `Billing` interface
that a payment provider can replace. The manifest's `billing` member is
reserved for that.

**Audit.** These go to the audit log:

- apps: `app_created`, `app_updated`, `app_approved`, `app_installed`,
  `app_uninstalled`, `app_scopes_changed`, `app_quota_changed`,
  `app_keys_rotated`, `app_deleted`, `app_listed`,
  `app_credits_granted`
- communities: `community_*`
- `self_serve_policy`, `directory_settings`

### Not yet

- Files in bundles.
- SSE delivery.
- A join form on the web page (it opens the app instead).

