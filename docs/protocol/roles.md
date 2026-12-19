# Roles and moderation

Roles, moderation, auto-mod, emoji, polls and events.
Part of the [protocol reference](README.md).

## Roles, moderation, auto-mod, emoji, polls and events (`roles`, `moderation`, `automod`, `emoji`, `polls`, `events.rsvp`)

What a community needs from Slack and Discord, on signed events where
every replica must agree, and on the host where only the host can judge.
Spec §5.15 to §5.18 and §6.12 are normative for the ops.

**How Discord maps.** A Discord server is a set of spaces; a channel is a
space (spaces are the unit of membership, history and permission, so a
channel's permission overrides are the space's roles and its overrides of
the built-in roles). Spaces have no smaller areas with their own
membership, so there are no per-post overrides. A server-wide role
becomes the same role id in each space (an importer or the community
layer writes the `role_set`s).

### Permissions and `can`

A permission is a dotted name: `ai.borrow`, `apps.manage`, `apps.use`, `attach`,
`comment.create`, `community.manage`, `emoji.manage`, `events.create`,
`invite.create`, `manage.members`, `manage.posts`, `manage.roles`,
`manage.space`, `members.moderate`, `mention.everyone`,
`moderate.automod`, `moderate.ban`, `moderate.kick`, `moderate.timeout`,
`polls.create`, `polls.vote`, `post.create`, `react`, `stage.moderate`,
`voice.connect`, `voice.manage`, `voice.moderate`, `voice.screen`,
`voice.speak`, `voice.video` (`GET /v1/permissions` lists them with what
each allows).
An account's set is its built-in role's defaults (below), then the
space's override of that role, then each custom role it holds, lowest
position first, each adding `allow` and taking away `deny`: the higher
role wins. Owners have everything; a timeout takes away
`attach`, `comment.create`, `events.create`, `invite.create`,
`mention.everyone`, `polls.create`, `polls.vote`, `post.create`, `react`,
`voice.screen`, `voice.speak` and `voice.video` until it ends.

| Built-in | Defaults | Position |
| --- | --- | --- |
| guest | apps.use, comment.create, polls.vote, react | 0 |
| agent | guest's + attach, mention.everyone, polls.create, post.create | 0 |
| member | agent's + ai.borrow, events.create, voice.connect, voice.screen, voice.speak, voice.video | 0 |
| reviewer (Artisan) | member's + members.moderate | 0 |
| admin | all | 1000 |
| owner | all, always | 1001 |

Custom roles sit at positions 1 to 999. These defaults are exactly the
rules from before roles (the protocol's, voice's and communities'), so
existing spaces behave as they did; a voice room's `allow_guests` and
`allow_agents` still let guests and agents in on top; Maesters
and server admins are server-level and unchanged. Reviewers keep
resolving posts and accepting runs (those checks still use the built-in
role).

**The one check.** Every permission question goes through one function:
`Store::can(account, space, perm)` in `blastfurnace-engine` (what the
signed log says, timeouts included) and, on the server,
`blastfurnace_server::perms::can(store, account, space, perm)`, which
refuses unknown names and adds what only the host decides (auto-mod
timeouts). Voice calls it with `voice.*` and `stage.moderate`;
communities and bot apps through `community::can` (`community.manage`,
`invite.create`, `members.moderate`, `apps.manage`, `apps.use`), which
adds only the community's own settings (server admins moderate every
community; guests run commands when the community allows). Add a name to
`blastfurnace_proto::perms::PERMS` (and its defaults) rather than checking
roles by hand.

**Enforced on every replica.** Roles, holders, overrides, bans and
timeouts are signed ops in the space's log, so every replica holds what
`can` reads. The new ops (`role_set`, `role_assign`, `moderate`,
`emoji_set`, `poll_set`, `poll_vote`) are checked by host and replicas
alike; the older ops' permission rules are checked by replicas too once
the space has a role or override (before that, by the host only, as
always, so old logs replay unchanged). A replica that meets an event the
rules refuse doesn't apply it and counts a security warning (`status`).
Timeouts and slow mode go by the host's clock, so only the host checks
them.

**Hierarchy.** An account's highest position is the larger of its
built-in role's and its custom roles'. You manage only what is below your
highest: make, change, remove and hand out roles whose position is below
it; override a built-in role below it (only an owner overrides `admin`);
grant or deny only permissions you hold; time out, kick or ban only
people you outrank. Admins and owners keep the built-in rules for adding
and removing members; someone managing members through a custom role
works below their highest.

```json
{"action": "role_set", "space": "s_…", "role": "mods", "name": "Moderators", "color": "#e67e22",
 "position": 10, "mentionable": true, "allow": ["moderate.timeout", "moderate.kick", "manage.posts"]}
-> event {"kind": "role_set", "role": "mods", "name": "Moderators", "color": "#e67e22", "position": 10,
          "mentionable": true, "allow": ["moderate.timeout", "moderate.kick", "manage.posts"]}

{"action": "role_set", "space": "s_…", "role": "member", "deny": ["mention.everyone"]}
-> event {"kind": "role_set", "role": "member", "deny": ["mention.everyone"]}

{"action": "role_assign", "space": "s_…", "role": "mods", "handle": "ken"}
-> event {"kind": "role_assign", "account": "a_…", "role": "mods", "on": true}

{"action": "can", "space": "s_…", "permission": "voice.speak"}  -> {"can": true, "permission": "voice.speak"}
{"action": "permissions", "space": "s_…", "handle": "ken"}
-> {"account": "a_…", "role": "member", "roles": ["mods"], "highest": 10,
    "permissions": ["apps.use", "attach", …], "timed_out_until": null, "slow_mode": 0}
```

`roles {space}` (`GET /v1/spaces/{id}/roles`) lists the space's roles and
overrides with their holders, the built-in roles' defaults and positions,
and the viewer's own permissions; `GET /v1/spaces/{id}/permissions?account=`
answers for anyone in the space, auto-mod timeouts included.

### Moderation

`moderate` is one signed op; the moderation log is the space's
`moderate` events plus auto-mod's acts.

| Action | Needs | Client action |
| --- | --- | --- |
| `timeout` `{account, until}` (at most 366 days) / `untimeout` | `moderate.timeout`, outranking them | `timeout {space, handle, minutes, reason?}`, `untimeout` |
| `warn` `{account, reason}` | `moderate.timeout`, outranking them | `warn` |
| `kick` `{account}`, then `member_remove` | `moderate.kick`, outranking them | `kick {space, handle, reason?}` |
| `ban` `{account, delete_hours?}`, then `member_remove` and `delete`s | `moderate.ban` (outranking them if they're in) | `ban {space, handle, reason?, delete_hours?}` |
| `unban` | `moderate.ban` | `unban` |
| `slow_mode` `{seconds}` (0 to 21600) | `manage.space` | `slow_mode {space, seconds}` |

```json
{"kind": "moderate", "action": "timeout", "account": "a_…", "until": 1797241766378, "reason": "cool off"}
{"kind": "moderate", "action": "ban", "account": "a_…", "reason": "spam", "delete_hours": 24}
{"kind": "moderate", "action": "slow_mode", "seconds": 30}
```

A banned account can't be added back (or join an open space) until
unbanned, and a holder of `moderate.ban` may delete a banned person's
posts and comments (`ban` with `delete_hours` signs those deletes; at
most 7 days back). Slow mode doesn't slow people with `manage.posts`,
`moderate.timeout` or `members.moderate`, or agents. Communities'
`community_moderate` (mute, timeout, ban, unmute, unban) and
`slow_mode_secs` are this same model: @furnace signs the `moderate` event
for the community moderator (a mute is a 366-day timeout), so there is one
set of timeouts, bans and slow mode, in the log. `mod_log {space, limit?}` (`GET /v1/spaces/{id}/modlog`,
for anyone with a `moderate.*` permission or `manage.space`) answers
`{entries: [{by: moderator|automod, actor?, action, account, reason, until?, seconds?, at, …}], state: {bans, timeouts, slow_mode}}`, newest first.

### Auto-mod

Per-space rules the host runs on every post, comment, edit and poll
before ordering it. Members sign their own events, so the host can only
take, refuse or hold one: a refused event's error says `automod: …`;
a held one is kept, signed, and its error says `held: …`
to its author, until a moderator approves it (the event goes in the log
as signed; every rule is checked again) or rejects it (dropped).
Connectors, integration tokens, space hooks and bridges reach the log
through the same `POST /v1/events`, so the rules see them too; the
server's own @furnace messages don't. A warning lets the event in and
adds `warning` to its result.

```json
{"action": "set_automod", "space": "s_…", "config": {
  "enabled": true,
  "exempt_roles": ["mods"],
  "rules": [
    {"id": "words", "kind": "keyword", "action": "block", "words": ["badword", "scam*"], "regex": ["fr[e3]{2} n[i1]tro"]},
    {"id": "links", "kind": "links", "action": "block", "domains": ["evil.example"]},
    {"id": "invites", "kind": "invites", "action": "hold", "alert": true},
    {"id": "flood", "kind": "mentions", "action": "hold", "max": 5},
    {"id": "spam", "kind": "repeat", "action": "timeout", "count": 3, "window_secs": 60, "timeout_secs": 600},
    {"id": "new", "kind": "new_account", "action": "hold", "min_age_hours": 24},
    {"id": "caps", "kind": "caps", "action": "warn", "min_len": 12, "ratio": 0.7, "exempt_roles": ["member"]}
  ]}}
```

- Kinds: `keyword` (whole words; `*` at either end matches more letters;
  and case-insensitive regular expressions), `links` (blocked domains and
  their subdomains, or `all_links` but `allow_domains`), `invites` (invite
  links to Discord, Telegram, WhatsApp, Slack, Guilded), `mentions`
  (`max` distinct @mentions), `repeat` (`count` identical messages in
  `window_secs`), `new_account` (younger than `min_age_hours`), `caps`.
- Actions, in rising order (the strongest tripped rule wins): `alert`,
  `warn`, `timeout` (refuses it and times them out for `timeout_secs`;
  auto-mod timeouts are the host's, not the log's), `hold`, `block`. A
  rule with `alert` (and every hold) also tells the space's moderators in
  their direct messages with @furnace, with a card (`automod_alert`)
  whose Approve and Reject buttons run `automod_review`.
- Exemptions: `exempt_roles` (custom role ids or built-in role names) for
  the space or per rule; people with `moderate.automod` or `manage.posts`
  are never screened.
- Safe regular expressions: the `regex` crate runs in linear time (no
  backtracking); each rule's patterns are at most 20, of at most 200
  characters, and compile within 256 KiB; anything bigger is refused when
  the rules are saved. At most 30 rules and 500 words a rule.
- An end-to-end encrypted space's words are sealed, so only `new_account`
  can trip there.

`automod {space}`, `set_automod {space, config}`
(`GET`/`PUT /v1/spaces/{id}/automod`, `moderate.automod`),
`automod_held {space}` (`GET /v1/spaces/{id}/automod/held`),
`automod_review {hold, decision: approve|reject}`
(`POST /v1/automod/held/{id}`).

### Custom emoji and stickers

`emoji_set` adds a space's `:name:` emoji or sticker (`emoji.manage`);
the image is uploaded first like an attachment (`files.attachments`) and
checked by the host like one: PNG, GIF or WebP; emoji at most 256 KiB and
128×128, stickers 512 KiB and 320×320 (the size rules are stateless, so
every replica checks them). Server admins add server-wide ones
(`server_emoji_add`, `POST /v1/emoji`), kept by the host. A reaction may
be `:name:` (2 to 32 of `a-z0-9_`); the host refuses a name that is
neither the space's nor the server's. Members of the space (anyone signed
in, for server-wide ones) may download the image. `GET /v1/emoji` lists
the server's and the caller's spaces' emoji, `GET /v1/spaces/{id}/emoji`
one space's and the server's (the `emoji` action).

```json
{"action": "emoji_add", "space": "s_…", "name": "party_blob", "file": "/path/party.png"}
-> event {"kind": "emoji_set", "name": "party_blob", "file": {"id": "f_…", "name": "party.png", "mime": "image/png",
          "size": 2048, "sha256": "…", "width": 64, "height": 64}}
{"action": "emoji", "space": "s_…"}
-> [{"name": "party_blob", "code": ":party_blob:", "sticker": false, "scope": "space",
     "url": "/v1/files/f_…", "file": {…}}]
{"action": "react", "target": "p_…", "emoji": ":party_blob:"}
```

### Polls

`poll_create {space, question, options, multi?, anonymous?, closes_in_minutes?, results?, post?}`
puts a poll on your post (or makes a post with a `poll` card whose
buttons vote: `poll_vote` card action, `{poll, choice}`), signing
`poll_set`. `poll_vote {poll, choice | choices}` signs `poll_vote`,
replacing your earlier vote; `poll {poll}` (`GET /v1/polls/{id}`) answers
the poll with `tally`, `voters`, `mine` and `open`, or `hidden: true`
with no tally when `results` says not yet (`after_vote`, `after_close`;
the poll's author and `manage.posts` always see it). `poll_close {poll}`
signs the closing `poll_set` and comments with a `poll_results` card.

```json
{"kind": "poll_set", "poll": "q_…", "post": "p_…", "question": "Lunch?", "options": ["Ramen", "Soba"],
 "closes_at": 1797245000000, "results": "always"}
{"kind": "poll_vote", "poll": "q_…", "choices": [1]}
```

**Anonymous polls.** A signed vote shows its voter to every member, so an
anonymous poll's votes aren't events: `poll_vote` sends them to the host
(`POST /v1/polls/{id}/vote {choices}`), which keeps one vote per account,
refuses votes once closed, and answers only the tally. The host knows who
voted for what; nobody else does. For signed polls, `results` is a hint to
apps: the votes are in the log every member holds.

### Community events and RSVP (`events.rsvp`)

The team calendar's events gain a place, a repeat and RSVPs.
`event_create {space, title, start, end?, location_kind: voice|url|place, location?, notes?, recur?: daily|weekly|monthly, recur_count?, remind_minutes?, announce?}`
(`POST /v1/calendar/community`, `events.create`) adds it (times in ms; it
also shows on the calendar and its iCalendar feed, in UTC); `announce`
posts it with an `event` card whose buttons run `event_rsvp`. A repeat
makes up to 52 occurrences (a monthly one skips months without its day).
`event_rsvp {event, status: going|interested|none}`
(`POST /v1/calendar/community/{id}/rsvp`) answers; it schedules Bellows
reminders `remind_minutes` (default 15) before each of the next 12
occurrences, on the announcement's thread or in the digest, and `none`
cancels them. `event {id}` and `events {space?}` answer
`{id, title, start, end, location_kind, location, recur, occurrences, next, going, interested, me: {status, reminders}, card, post}`.
