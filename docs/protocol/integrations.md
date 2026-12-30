# Integrations

Integration tokens, REST writes, space hooks, Slack, Microsoft Teams, project tools, Basecamp and messaging channels.
Part of the [protocol reference](README.md).

## Project tools (`tongs`)

Tongs connect a space to Linear, Jira Cloud, Asana, Trello, monday.com,
ClickUp or Kintone with an API token, so a team can link to the tool, work
beside it and later move off it. Tokens are kept in the server's encrypted
database and never answered.

| Route | |
|---|---|
| `POST /v1/tongs/projects {space, tool, token, email?, site?, key?}` | space admins; what the token can follow: `[{id, name, extra?}]` (a team, project, board or list; `extra` is a key or path). Nothing is kept |
| `POST /v1/tongs {space, tool, token, project, email?, site?, key?, name?}` | space admins; `project` is an id, key or name. `{id, tool, project: {id, name}, status}`; the first sync starts at once, then every 5 minutes |
| `GET /v1/tongs?space` | `[{id, space, tool, name, project: {id, name}, status, last_sync, error}]` |
| `POST /v1/tongs/{id}/sync`, `DELETE /v1/tongs/{id}` | members sync; space admins disconnect (posts stay) |
| `POST /v1/tongs/action {post, do, body?, status?, assignee?, due?}` | members; `do` is `comment`, `status`, `close`, `reopen`, `assign` or `due` |
| `GET /v1/tongs/statuses?post` | `[{id, name, done}]` the item can move to |
| `GET /v1/tongs/people?post` | `[{id, name, extra?}]` it can be assigned to (`extra` is an email or username) |

`tool` is `linear`, `jira` (also `email` and `site`, such as
`acme.atlassian.net`), `asana`, `trello` (also `key`, the API key the
token belongs to), `monday`, `clickup` or `kintone` (also `site`; see
[Kintone](#kintone-tongskintone)).

Each item becomes a Request post signed by @furnace, its body the item's
description, with a card of kind `linear_issue`, `jira_issue`,
`asana_task`, `trello_card`, `monday_item` or `clickup_task`. Its fields,
each present only when set, are Key, Status, Assignee, Priority, Due
(`YYYY-MM-DD`), Labels and Link. Its buttons all run `tool_action` with
params `{do, post}`: `comment`, `status` (whose params also carry
`statuses: [{id, name, done}]` when they fit), `assign`, `due`, and
`close` or, on a finished item, `reopen`. An item in a finished status
(Linear's completed, canceled and duplicate types, Jira's done category, a completed
Asana task, ClickUp's closed and done types, a monday label the column
marks done, a Trello card archived, marked complete or in a list called
Done) resolves its post; back again reopens it. A change of status made
in the tool adds a note ("Moved to In Review in Linear (was Todo)").
Comments arrive as system comments (`**Mia** on Linear:` and the text).

Write-back uses the connection's token. A comment passes the secret
firewall and is signed "— Name, from Blastfurnace"; its id is remembered so
the next sync doesn't bring it back. `status` takes an id or name from
`tool_statuses` (in Jira, through the workflow transition that reaches
it); `close` and `reopen` pick a finished or unfinished status (Done, or
To Do / Todo / Open first); `assignee` is an id, email or name from
`tool_people`, empty to unassign; `due` is `YYYY-MM-DD`, empty to clear.
After a change the server reads the item again and updates the card
without a note of its own beyond "Aiko moved it to Done in Linear".

**Jira's and Linear's project data** (with features `sprints`, `epics`,
`fields`). A Jira issue also becomes a task on its post, signed by @furnace, which
must be an agent of the space (agents may manage sprints, fields and
statuses, like admins): its sprint (the active one, else a future one,
else its last; the sprint field is found from `GET /rest/api/3/field`)
becomes one of the space's sprints with Jira's name, dates, goal and
state; an Epic issue becomes an `epic` and its children (`parent`, or
the older Epic Link) its children here; its status becomes a custom
status of the space with Jira's name and its category (To Do → `todo`,
In Progress → `doing`, Done → `done`); and its custom fields of a type
that fits (number, date, select, multi-select, text, URL; people are kept
as their names, as text) become the space's fields, select options
gathered as they're seen. Jira's ids are linked to ours, so later syncs
change the same sprint, field, status and task; a post that already has a
task (from the Smelter) keeps it, and its owner and priority. Values in
fields the space made itself stay. An issue's fix version becomes a
[version](projects.md#versions-and-putting-tasks-off-tasksversions) of the
space, with its description, release date and whether it's released or
archived; where Jira names several, the earliest unreleased one counts.
Versions are read again at each sync, as Jira doesn't call an issue updated
when its version is released. See [Projects](projects.md).

Versions and milestones a tool brings (feature `tasks.versions`) arrive
`started`, so following a tool takes no task off anyone's lists. A space
admin who wants one's tasks put off turns `started` off here, and it stays
off. A task put in one of the space's own versions stays there, and a
version released here stays released until the tool's own state changes.

A Linear issue becomes a task the same way:

| Linear | Here |
|---|---|
| Cycle | A sprint: its name or `Cycle N`, start, end, description as the goal; closed once Linear completed it. Made when an issue here is in it. A cycle renamed, moved or finished later is found by its own query; when one closes, the issues still open in it here are read again, as Linear passes them to the next cycle |
| Project | An `epic` on a post of its own (a project isn't an issue), with a `linear_project` card: Status, Assignee (the lead), Due (the target date), Link, and no buttons (`tool_action` refuses it). The body is the project's summary and overview. Its status's type is the task's status (backlog, planned and paused → `todo`, started → `doing`, completed → `done`, canceled → `cancelled`) and its name is on the card only, as project statuses aren't ones an issue can have. Deleted, or archived unfinished, it's cancelled. Finished projects are left out unless an issue that is here is in them |
| Parent issue | The task's `parent` |
| Project of an issue with a parent issue | A task has one parent, and the parent issue, the closer of the two, wins: its project is its top issue's epic, so the epic's roll-up still counts it. The issue's own project is kept in a text field, Project. If the parent issue isn't here (another team's, or finished before), the task goes under the project and the parent's key is in a text field, Parent issue |
| Project milestone | A [version](projects.md#versions-and-putting-tasks-off-tasksversions) of the project's epic, with its name, description and target date; released when Linear counts it done. Made, and brought up to date, when an issue here is in it |
| Estimate | A number field, Estimate (points). Linear's estimates are points on a scale each team picks (T-shirt sizes are stored as points too: 1, 2, 3, 5, 8, 13, 21), never a time, so `estimate_minutes` isn't set. 0 is an estimate; none isn't |
| Workflow state | A custom status with its name; triage, backlog and unstarted → `todo`, started → `doing`, completed → `done`, canceled and duplicate → `cancelled`. `duplicate` isn't offered in `tool_statuses`: Linear sets it itself |
| Labels, assignee, priority, due | As Jira's: labels and the due date on the task, all of them on the card; the task's owner and priority stay as people here set them |

The project's name in an issue's Project field is the one it had when the
issue last changed. Initiatives and relations aren't read.
Linear's ids are linked to ours, so later syncs change the same sprint,
epic, field and task, and an item read again unchanged writes nothing.
Connections that bring the same tool (in Jira, the same site) into one
space share these links, as does an import into it. Nothing but the
actions above is written back: a sprint, epic or status set on the task
here isn't sent to Jira or Linear, and the next change there replaces it.

When @furnace isn't an agent or admin of the space, or the space is
end-to-end encrypted, it can't make sprints, fields and statuses. The
posts, tasks, epics and parents still come, with the built-in statuses,
and the sprint and field values are labels (`cycle:Cycle 5`,
`estimate (points):3`); the connection's `error` says so. Where it is only
a member, the tool's comments are ordinary comments of its, not system ones. Once it's made
an agent, the next sync reads recent items again and fills them in.

**Limits.** A tool that answers 429 (or Linear's `RATELIMITED` error) is
asked again after its `Retry-After`, or when Linear's headers say its
budget is back, up to three times and 30 seconds a time. A longer wait
ends the sync with an error on the connection; the server leaves the
connection alone until then, and the next sync starts where the last good
one did. A Linear sync takes four requests or a few more (a personal key
has 2,500 an hour), and a page of issues costs about 4,000 of the 10,000
points one query may. Comments past an issue's first 25 are read on; one
sync reads up to 10,000 issues, and 50 labels an issue.

The first sync reads up to 200 recently updated items and leaves out
those already finished; later syncs read what changed since the last one
(with three minutes' overlap). Webhooks are not used yet. A connection's
config records `auth: token`; OAuth can be added beside it.

### Kintone (`tongs.kintone`)

A Kintone app is a table its owner designs, so a connection says which
field is the title, text, assignee and due date and what its process
statuses mean. A token belongs to one app.

| Route | |
|---|---|
| `POST /v1/tongs/projects {space, tool: "kintone", site, project, token}` | one row: `{id, name, fields: [{code, label, type}], statuses: [name], suggested: {title_field, body_field?, assignee_field?, due_field?}, status_map: {status: todo\|doing\|done\|cancelled}, readers, agents, open, warnings}`. `type` is Kintone's (`SINGLE_LINE_TEXT`, `USER_SELECT`, …). `readers` is how many people in the space could read the records, `agents` how many agents, `open` whether anyone on the server may join it |
| `POST /v1/tongs {…, fields?, status_map?, name?}` | `fields` is shaped as `suggested`. Left out, the guess is used; a status left out of `status_map` keeps its guess |
| `POST /v1/tongs/{id} {fields?, status_map?, name?, token?}` (`tool_update`) | space admins; changes them and answers the row, with the mapping in use in `mapping` and `status_map`. When the mapping changed, the posts that are here are written again over the next syncs. `{}` changes nothing and reads the form again |
| `GET /v1/tongs` | a Kintone connection also has `site`, `fields` and `status_map` |

`site` is `acme.cybozu.com` or `acme.kintone.com`, one name under either
and nothing else. `project` is the app's number (`12` in
`https://acme.cybozu.com/k/12/`), `guest/5/12` for an app in guest space 5,
or the app's whole address (`https://acme.cybozu.com/k/guest/5/12/`), whose
host must be `site`'s. Answers have it as `12` or `guest/5/12`.

**A record** is a Request post with a `kintone_record` card and a task.

| Kintone | Here |
|---|---|
| Title field (text, number, choice, …) | The title; empty, the app's name and the record's number |
| Text field (text, rich text) | The start of the post |
| Assignee field (a user selection, or the process's assignee) | Assignee on the card; the task's owner is set by people here, or by an import |
| Due field (date, date and time) | Due |
| Process status | Status, a custom status of its name and category, and the task's status |
| Number, date, one choice, several choices, link, short text | A custom field of that type, and up to 8 on the card |
| Every other field, and the same ones | A field and value table in the post; long texts under a heading |
| Table (subtable) | A table in the post |
| Attachments | Their names in the post (an import also attaches the files) |
| Record number, link | Key, Link |
| Comments | Comments, as the other tools' |
| Related records | Not given by the API; `warnings` names them |
| Who changed it last, and when | Not kept |

A number of more than 15 digits stays text in the post, so no digit is
lost. Times are shown in Japan's time for cybozu.com and UTC for
kintone.com.

**Writing back.** `tool_statuses` answers only the moves the app's process
allows from here; some ask who takes the record next (send `assignee`, a
login name, with the status). `assign` and
`due` write the mapped fields. Every write names the record's last known
revision. If someone changed the record meanwhile Kintone refuses it:
nothing is written, the post is brought up to date, and the answer is an
error that starts `conflict:`. Kintone shows everything a token does as
Administrator; comments are signed with the member's name. A token can
move a status only when nobody in particular, or Administrator, is the
record's assignee.

**Syncs.** Every five minutes: records updated since the last one (with
overlap), a check of up to 500 known records for deleted ones, and
comments of changed records and of four others in turn, as Kintone doesn't
say whether a comment counts as an update. A record deleted there stays
here, resolved, its task cancelled, its card saying so. An app has 10,000
requests a day for everything that uses it. A quiet connection makes about
1,800 and one connection is held to 3,000: from 2,000 it syncs every 20
minutes and reads changes only, and at 3,000 it rests until Kintone's count
starts again (0:00 UTC), saying so in `error`. A 429 is waited for like
other tools'.

Errors name the permission a token lacks, and never quote Kintone's
message, which can hold a record's values.

## Basecamp (`basecamp`)

A space follows a Basecamp 4 account: each to-do becomes a Request post
with a card (project, list, who it's assigned to, due date, link) and
Comment and Complete buttons, each message-board message a Discussion
post, and comments on them comments on the post. Completing or reopening
a to-do in Basecamp resolves or reopens its post. The server asks
Basecamp what changed every few minutes. Tokens stay in the server's
encrypted database; Basecamp's export is web pages, so the Smelter imports
Basecamp through this API only ([smelter.md](smelter.md)).

A space admin registers an app at launchpad.37signals.com/integrations
with the redirect URI `<public URL>/v1/basecamp/oauth`, adds the
connection and opens the `sign_in` link in a browser. @furnace signs
the posts, so it must be in the space (as an agent) first.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `POST /v1/basecamp` | `{space, client_id, client_secret, account?, name?}` (`account`: which Basecamp account, when the person has several) | `{id, status: "needs sign-in", sign_in, redirect_uri}`; space admins (`connect_basecamp`) |
| `GET /v1/basecamp?space=` | | `[{id, space, name, status, last_sync, error}]` in the caller's spaces (`basecamps`) |
| `GET /v1/basecamp/oauth?code=&state=` | | Where Launchpad sends the browser back; an HTML page that says whether it worked |
| `POST /v1/basecamp/{id}/sign_in` | `{code?}` | `{sign_in}`: a fresh link; space admins (`basecamp_sign_in`). With the code the browser showed, by whoever started the sign-in: `{status: "connected"}` (see `signin.code` in ai-mcp.md) |
| `POST /v1/basecamp/{id}/sync` | | `{ok, events}`: reads what changed now; members of the space (`basecamp_sync`) |
| `DELETE /v1/basecamp/{id}` | | `{ok: true}`: stops following the account; space admins (`disconnect_basecamp`) |
| `POST /v1/basecamp/action` | `{post, do: comment\|complete\|reopen, body?}` | Acts in Basecamp on the to-do or message the post came from, with the connection's token; comments go through the secret firewall first (`basecamp_action`, and the card's buttons) |

## Slack (`slack`)

A live bridge between Slack channels and spaces, so a team can run
Blastfurnace alongside Slack and move over. A server admin connects a
Slack app once; space admins link channels to their spaces (several
channels may feed one space, a channel feeds one space). Tokens are kept
in the server's encrypted database and never answered.

| Route | |
|---|---|
| `POST /v1/slack {bot_token, signing_secret?, app_token?}` | server admins; checks the token with `auth.test`. One connection per workspace (connecting again replaces its tokens). `{id, team, team_name, bot_user, status, socket_mode, events_url}` |
| `GET /v1/slack` | `{connected, connections: [{id, team, team_name, bot_user, status, socket_mode, socket, last_event, links}]}`; server admins also see `error` and `events_url` |
| `DELETE /v1/slack?connection` | server admins; unlinks its channels too (posts stay) |
| `POST /v1/slack/links {space, channel, connection?, outbound?}` | space admins, with @furnace in the space, who are server admins or whose confirmed Slack identity (`link_me`) is in the channel; `channel` is an id (`C…`) or name (`#general`). The app joins a public channel it isn't in. `{id, connection, space, channel, channel_name, outbound, note?}` |
| `GET /v1/slack/links?space` | `[{id, connection, space, channel, channel_name, outbound, team_name, created_at}]` |
| `DELETE /v1/slack/links/{id}` | space admins |
| `POST /v1/slack/links/{id}/backfill {limit?, replies?}` | space admins; reads up to `limit` (100; at most 1,000) recent messages and, unless `replies` is false, the replies of up to 50 threads, oldest first. `{posts, comments, read, threads}`; what's already here is skipped |
| `POST /v1/slack/link_me {unlink?}` | `{code, expires_at, how}`: a one-time code (15 minutes) to send the app in a direct message; `unlink` forgets your Slack identity |
| `GET /v1/slack/people?connection` | server admins; `[{connection, user, name, avatar, email, account, handle}]` |
| `POST /v1/slack/people {user, account?, connection?}` | server admins; links a Slack user to an account (id or `@handle`), or unlinks without `account` |
| `POST /v1/slack/events` | Slack's Events API (see below); no bearer token |

`connection` may be left out while only one workspace is connected.

**Inbound.** A top-level message in a linked channel becomes a Discussion
post signed by @furnace: its title the first line, its body the text as
Markdown (Slack's `*bold*`, `~strike~`, `<url|label>`, `<#C…|name>` and
`<!here>` converted; `<@U…>` becomes `@handle` for a linked person, so the
mention reaches them, otherwise their name in bold). A thread reply (and a
broadcast reply) becomes a comment on its thread's post; if the thread's
first message hasn't been seen, it is fetched and filed first. Files
arrive as links (`📎 [name](permalink)`). Every post and comment from
Slack carries a card:

```json
{"kind": "slack_message", "title": "Mia in #general",
 "fields": [{"label": "Source", "value": "Slack"},
            {"label": "Channel", "value": "#general"},
            {"label": "From", "value": "Mia (@mia)"},
            {"label": "Link", "value": "https://acme.slack.com/archives/C0123ABCDE/p1700000000000100"}]}
```

`From` has the `(@handle)` only when the person is linked. An edit in Slack
edits the post (title and body) or comment; a delete makes the body
`_Deleted in Slack._` and puts a `State: Deleted in Slack` field first on
a post's card. Common reactions (👍 👎 ❤️ 🎉 ✅ 👀 🔥 🚀 and a few more)
are mirrored as @furnace's reaction while anyone in Slack has them. The
text passes the secret firewall: secrets are redacted unless the firewall
is off or only warns. Messages from other apps are filed under the app's
name; channel joins, topic changes and the like are not. Each event is
handled once (Slack's retries are dropped by `event_id`).

**Outbound.** A post written in a linked space goes to the space's first
linked channel with `outbound` (bold title, then the body), and a comment
to its post's thread; a post Slack hasn't seen is sent first when someone
comments on it. They are sent with `chat.postMessage` as the app with
`username` set to the writer's name (with `chat:write.customize`; without
it, the name goes in front of the text). Edits follow with `chat.update`,
deletes with `chat.delete`. The text passes the outbound firewall
(secrets always redacted), Markdown becomes mrkdwn, `@handle` of a linked
person becomes `<@U…>`, and it is cut at 3,900 characters. @furnace's own
events (everything that came from Slack, or from other connectors) are
not sent, and Slack's copy of our own messages (by our `bot_id` or bot
user) is not filed again. System comments are not sent.

**Identities.** A Slack person is an external identity: a name
(`display_name`, else `real_name`), an avatar URL and an email, read with
`users.info` and kept a day. It is linked to an account when the person
sends the app the code from `slack_link_me` in a direct message (the app
answers), or a server admin confirms a match (`slack_confirm`), say after
checking the email in `slack_people`.

**Events endpoint.** Every request to `/v1/slack/events` must carry
`X-Slack-Request-Timestamp` within five minutes of the server's clock and
`X-Slack-Signature` equal to `v0=` and the hex HMAC-SHA256 of
`v0:{timestamp}:{raw body}` keyed with a connection's signing secret,
compared in constant time; otherwise 403. `url_verification` is answered
with `{"challenge": …}`. Events are handled before the answer (they're
quick); a failure is logged rather than answered, so Slack doesn't retry
it. With an app-level token the server also keeps a Socket Mode
connection (`apps.connections.open`, then a WebSocket): every envelope is
acknowledged with its `envelope_id`, `events_api` payloads are handled the
same way, and `disconnect` or a dropped socket reconnects.

**Rate limits.** A Web API call answered 429 (or `ratelimited`) waits for
its `Retry-After` and tries again, up to three times (a wait over 60
seconds fails the call and is recorded on the connection).

## Microsoft Teams (`teams`)

A live bridge between channels of the organisation's own Microsoft Teams
and spaces, the sister of the [Slack bridge](#slack-slack): the same
links, cards, codes and firewall. A server admin connects a Teams app
once; someone adds the app to each team it should see; space admins link
channels to their spaces (several channels may feed one space, a channel
feeds one space). The client secret is kept in the server's encrypted
database and never answered.

| Route | |
|---|---|
| `POST /v1/teams {tenant, client_id, client_secret}` | server admins; signs in to the tenant to check the secret. `tenant` is its id or one of its domains. Connecting again replaces the secret. `{id, tenant, tenant_name, status, events_url, consent_url, manifest, how}`; `consent_url` is null, as no organisation-wide consent is needed |
| `GET /v1/teams` | `{connected, connections: [{id, tenant, tenant_name, status, links, teams, last_event}], events_url?}`; server admins also see `error`, `events_url` and `consent_url`. `status` is `connected` or `sign_in` (Microsoft refuses the secret) |
| `DELETE /v1/teams?connection` | server admins; unlinks its channels too (posts stay) |
| `GET /v1/teams/manifest?connection` | server admins; `{manifest, events_url, how}`: the Teams app's `manifest.json` |
| `GET /v1/teams/channels?connection&query` | space admins; channels of the teams the app is in: `[{connection, team, team_name, channel, channel_name, kind, available, reason?, linked}]`. `kind` is `standard`, `private` or `shared`; only standard channels are `available` |
| `POST /v1/teams/links {space, team, channel, connection?, outbound?}` | space admins, with @furnace in the space. `{id, connection, space, team, team_name, channel, channel_name, outbound, note?}`. End-to-end encrypted spaces can't be linked |
| `GET /v1/teams/links?space` | `[{id, connection, space, team, team_name, channel, channel_name, outbound, error, created_at}]` |
| `DELETE /v1/teams/links/{id}` | space admins |
| `POST /v1/teams/links/{id}/backfill {limit?, replies?}` | space admins; reads up to `limit` (100; at most 1,000) recent threads and, unless `replies` is false, the replies of up to 50, oldest first. `{posts, comments, read, threads}`; what's already here is skipped |
| `POST /v1/teams/link_me {unlink?}` | `{code, expires_at, how}`: a one-time code (15 minutes) to send the app in a Teams chat; `unlink` forgets your Teams identity. Agents can't |
| `GET /v1/teams/people?connection` | server admins; `[{connection, user, name, account, handle}]` |
| `POST /v1/teams/people {user, account?, connection?}` | server admins; links a Teams person to an account (id or `@handle`), or unlinks without `account` |
| `POST /v1/teams/events` | the bot's messaging endpoint (see below); no Blastfurnace token |

`connection` may be left out while only one is connected.

**What the app sees.** The app asks for one permission,
`ChannelMessage.Read.Group`, which the owner of a team gives for that team
alone when adding the app (resource-specific consent). It reads nothing in
teams it isn't in, and the server keeps only linked channels' messages.
No organisation-wide Microsoft Graph permission is used.

**Inbound.** A message that starts a thread becomes a Discussion post
signed by @furnace (its title the subject, else the first line); a reply
becomes a comment. A reply to a thread that hasn't been seen brings the
thread's first message along; if that can't be read, the reply starts a
post. Teams' HTML becomes Markdown: bold, italic, strike, links, lists,
quotes, code, tables and emoji are kept; `<at>` becomes `@handle` for a
linked person, otherwise the name in bold; colours, sizes and layout are
dropped. Files become links (`📎 [name](url)`, opened with the reader's
Microsoft account); cards, inline images, polls and the like become a line
saying to open them in Teams. Each carries a `teams_message` card with
the fields `Source` (`Microsoft Teams`), `Channel`, `From` and `Link`, as
Slack's. Edits follow; a delete makes the body `_Deleted in Microsoft
Teams._` with a `State` field, and undoing it in Teams brings the text
back. Reactions (like, heart, laugh, surprised, sad, angry) are mirrored
as @furnace's. Messages of other bots and of Workflows aren't delivered by
Microsoft, so they arrive only through a backfill.

**Outbound.** A post goes to the space's first linked channel with
`outbound`, a comment to its post's thread; edits and deletes follow.
Teams lets an app write only as itself, so the first line is the writer's
name in bold (with "AI agent" for an agent). Linked people can be
mentioned; nobody else and no channel can. Text is cut at 20,000 bytes
with a link-free end; files aren't carried. Messages wait in a queue in
the database and leave one at a time per channel, in order: `429` waits
for its `Retry-After`, other passing failures back off from 2 seconds to
an hour, and after a day a message is given up and the link's `error` says
why. If Microsoft accepts a message but the answer is lost, it can arrive
twice. @furnace's own events aren't sent and the app's own messages aren't
filed, so nothing echoes.

**Events endpoint.** Every request must carry a token Microsoft signed
(RS256, with a key from the Bot Connector's published list endorsed for
`msteams`), issued by `https://api.botframework.com` for this app's id, in
date (five minutes of leeway) and naming the activity's own `serviceUrl`;
otherwise 401. The activity must come from Teams and from the connected
tenant, and `serviceUrl` must be one of Microsoft's hosts over https;
otherwise 403. A body over 1 MB is 413. Accepted activities are queued and
answered at once; a repeated delivery is dropped.

**Not carried.** Private and shared channels (listed with the reason),
group chats, other organisations' Teams (Microsoft allows this kind of
app only in the organisation that registered it), and the US Government
and China clouds.

## Messaging channels (`channels`, `channels.inbound`)

Tuyeres send Bellows nudges, reminders, digests and @mentions to the
messaging apps people already use, and take their answers back:
Telegram, Discord, Matrix, WhatsApp (Business Cloud API), LINE, SMS
(Twilio; NTT CPaaS in Japan for urgent alerts) and email (through a
relay's HTTP endpoint). In-app delivery is
unchanged; channels come on top.

| Route | |
|---|---|
| `GET /v1/admin/channels` | server admins; every channel: `[{kind, name, configured, enabled?, inbound?, config?, secrets_set?, webhook_url?, error?, linked, capabilities}]`. Secrets are never answered, only named in `secrets_set` |
| `PUT /v1/admin/channels/{kind} {enabled?, inbound?, …config}` | server admins; saves settings (fields flat or under `config`; an empty string removes one), checks the credentials with the platform and registers the webhook or commands where it can (`skip_check: true` to skip). Secrets the server generates are answered once, in `show_once` |
| `POST /v1/channels/link {kind}` | `{kind, code, expires_at, how}`: a one-time code (15 minutes, the last one asked for) to send to the channel's bot |
| `GET /v1/channels/identities` | `{identities: [{id, kind, external, name, linked_at, last_inbound}], available: [{kind, name}]}` |
| `DELETE /v1/channels/identities/{id or kind}` | unlink |
| `GET /v1/channels/prefs`, `PUT /v1/channels/prefs` | `{channels: [kind…], fallback, kinds: {nudges, reminders, digests, mentions}, quiet_start, quiet_end, tz_offset, digest_hour}`; the quiet hours and digest hour are the person's Bellows settings |
| `GET /v1/channels/receipts?limit` | `[{id, kind, purpose, status, reason, space, post, nudge, attempts, fallback_from, at, updated_at}]`, newest first (50, at most 500) |
| `GET/POST /v1/channels/hook/{kind}/{key}` | the platforms' webhooks (unauthenticated; see below) |
| `POST /v1/channels/sms/messages {to, body, from?, provider?, rcs?, buttons?, card?, cards?, urgent?}` | a text from an app (feature `sms.send`; see below): `201 {id, provider_id, status, channel, provider, parts}` |

`kind` is `telegram`, `discord`, `matrix`, `whatsapp`, `line`, `sms`,
`ntt_cpaas` or `email`. Their settings (secrets marked *):

| kind | settings | learnt on save |
|---|---|---|
| `telegram` | `token`*, `webhook_secret`* (generated) | `bot_username` |
| `discord` | `application_id`, `public_key`, `bot_token`* | `bot_username` |
| `matrix` | `homeserver` (https), `access_token`* | `user_id` |
| `whatsapp` | `phone_number_id`, `access_token`*, `app_secret`*, `verify_token`* (generated), `template`, `template_language`, `api_version` (default `v24.0`) | `display_phone` |
| `line` | `channel_access_token`*, `channel_secret`* | `basic_id` |
| `sms` | `account_sid`, `auth_token`*, `from` or `messaging_service_sid`, `rcs` (true: the Messaging Service has an RCS sender), `api_send` (true: apps may text any number through it), `events_url`, `events_secret`* (generated when `events_url` is set), `numbers` (up to 50 E.164 numbers apps may send `from`) | |
| `ntt_cpaas` | `api_host` (`{baseURL}.ibapi.nttcpaas.com`), `api_key`* (or `keychain:<service>`), `sender`, `monthly_cap_yen` (default 3000), `yen_per_message` (default 10; set your contract's price), `webhook_password`* (generated), `events_url`, `events_secret`* | |
| `email` | `send_url` (https), `from`, `send_token`*, `inbound_address`, `inbound_secret`* (generated) | |

Every channel also takes `enabled` (the kill switch: off, its webhook
answers 404 and messages fail over to the next channel), `inbound` (off:
nothing that comes in is read, receipts still count) and
`inbound_per_minute` (default 300). `capabilities` is `{inbound: webhook |
interactions | poll, verified_by, threaded_replies, buttons, receipts:
[delivered, read…], max_len, window_hours}`.

**RCS** (`sms` with `rcs: true` and a `messaging_service_sid` whose
sender pool has a Twilio RCS sender). Twilio tries RCS first and falls
back to SMS by itself. Buttons go as RCS suggested replies (at most 11,
titles cut at 25 characters) through one quick-reply content template per
number of buttons, made on first use; a phone without RCS gets the words.
A tapped reply comes back as `ButtonPayload`, the button's data, like a
Telegram or LINE button. `rcs:` is taken off the person's number, so one
person is one address however their phone answered. Receipts include
`read`. Twilio's RCS countries are listed at
twilio.com/docs/rcs/regional (Japan isn't one as of 2026-10).

**NTT CPaaS** (`ntt_cpaas`, SMS in Japan) carries urgent alerts only,
and is narrower than the other channels on purpose:

- it is off after the first save until an admin sets `enabled: true`;
- only urgent messages use it: an SLA breach on a ticket you own, or an
  app's text with `urgent: true`. Reminders, nudges, digests, mentions
  and the bot's own answers never go out by it;
- only to people who opted in, by texting their link code to the sender
  number (it needs a number that takes inbound texts), and only to `+81`
  numbers; `stop` ends it;
- each message counts `yen_per_message` for each SMS part (160 or 153
  characters of plain ASCII, 70 or 67 otherwise) against
  `monthly_cap_yen`, in Japan's calendar month; past the cap nothing goes
  out until the next month (`failed` receipts, 429 for apps). The count
  is when a message goes out, whatever NTT CPaaS reports later.
  `GET /v1/admin/channels` shows `month_spent_yen` and `monthly_cap_yen`;
- urgent alerts skip the person's quiet hours and noise settings.

`api_key: "keychain:<service>"` reads the key from the macOS Keychain
(`security find-generic-password -s <service> -w`) each time it sends,
so it isn't stored in the database. Messages go out with `POST
/sms/3/messages` (`Authorization: App <key>`); delivery reports and
inbound texts come to the webhook URL. In the portal's subscription
settings, choose HTTP Basic with user `blastfurnace` and the
`webhook_password`; callbacks without it are refused.

**Texts from apps** (`POST /v1/channels/sms/messages`, feature
`sms.send`): for an app such as Syrup that keeps its own texting. It
needs an integration token with the `sms` scope, which only a server
admin can make (and which stops working if they stop being one);
connector tokens never have it. `to` is E.164, `body` 1 to 1600
characters, `buttons` at most 11 (cut to 25 characters, RCS only).

A number that texted STOP to any SMS channel is refused first (403),
whatever the provider; see **STOP** below. Then the server picks the
provider:

1. `urgent: true`, NTT CPaaS on, and `to` is a number someone linked to
   `ntt_cpaas`: NTT CPaaS, within the cap (429 `{error}` past it);
2. otherwise `provider`, when the app names one (`twilio`, `vonage`,
   `plivo`, `aws_sms`, `solapi`, `ntt_cpaas`; 400 for any other);
3. otherwise, of the channels with `api_send: true`, the one whose
   `countries` (calling codes, such as `["+1"]` or `["+82"]`) match `to`
   best, by the longest code. A channel without `countries` takes any
   number. Ties go to Twilio, then Vonage, Plivo, Amazon, SOLAPI and
   NTT CPaaS. SOLAPI only sends to `+82` numbers and NTT CPaaS only to
   `+81`, within its cap;
4. otherwise 404, saying why.

`channel` is `rcs` when `rcs` was asked for and Twilio has RCS (Twilio
falls back to SMS by itself); `provider` names the provider that took
it.

**Providers that only send.** Each uses the customer's own account; its
keys are kept with the other channels' in the server's encrypted
database and never shown again. They take no webhooks and nobody links
to them, so Blastfurnace's own reminders never go through them.

| `kind` | Settings | How it sends |
| --- | --- | --- |
| `vonage` | `api_key`, `api_secret`, `from` | Messages API, `POST /v1/messages`, Basic auth |
| `plivo` | `auth_id`, `auth_token`, `from` | `POST /v1/Account/{auth_id}/Message/`, Basic auth; setting up reads the account |
| `aws_sms` | `access_key_id`, `secret_access_key`, `region`, `from?`, `configuration_set?` | AWS End User Messaging SMS `SendTextMessage`, Signature Version 4; give a key that may only send texts |
| `solapi` | `api_key`, `api_secret`, `from` | `POST /messages/v4/send-many/detail`, HMAC-SHA256; `from` is a sender number registered on the account (Korea requires it), in E.164 |

All of them, and `sms` and `ntt_cpaas`, take `api_send`, `countries`,
`from` and `numbers`.

These providers send nothing in to this server, so it never hears a STOP
sent to their numbers. Amazon keeps its own opt-out list (STOP replies to
its numbers) and refuses those numbers; that refusal comes back as 403.
Vonage, Plivo and SOLAPI carry app texts only once an admin sets
`opt_out: "provider"`, saying the account itself stops texts to people
who reply STOP (in the US and Canada the carriers and these providers do
this for registered numbers; in Korea, an advertising text needs its own
080 number to refuse it). Until then they are skipped, and naming one is
404.

**STOP.** A text that is only STOP, STOPALL, UNSUBSCRIBE, CANCEL, END,
QUIT, OPTOUT, REVOKE, 停止, 配信停止, 送信停止 or 수신거부, to the
`sms` or `ntt_cpaas` channel from any number, records that number; START,
UNSTOP, 再開, 配信再開 or 수신동의 forgets it. Each is audited
(`sms_opt_out`, `sms_opt_in`) without the number. Apps should still keep
their own consent records; the server's list is the floor.

**RCS rich cards** (Twilio, with `rcs: true` on a channel that has RCS):
`card: {title?, body?, media?, actions?}` sends one rich card (title up
to 200 characters, body up to 1600 and `body` when left out, media an
https image or video, up to 4 actions); `cards: [{title?, body, media,
actions}]` sends a carousel of 2 to 10 (title and body 160 characters
together, media required, 1 or 2 actions, the same kinds in the same
order on every card; `body` is shown only where carousels have text). An
action is `{type: reply | url | phone, title, value}`: a reply (title up
to 20 characters on a card, 25 in a carousel) comes back as
`ButtonPayload`, its value or else its title; `url` opens an https
address and `phone` calls an E.164 number (titles up to 25). Limits are
refused (400), never cut. Each card becomes a Twilio content template
(`twilio/card` or `twilio/carousel`), made once and reused for the same
content, with a `twilio/text` fallback for phones without RCS: the body,
then each link and number on its own line. `buttons` and cards don't
mix.

`from` (E.164) picks which of the channel's numbers the text leaves
from: the `sms` channel's `from` or one of its `numbers` (400
otherwise), sent to Twilio as `From`, beside the Messaging Service when
there is one. NTT CPaaS has one sender: an urgent text with a different
`from` goes by Twilio.

The text passes the secret firewall; each send is audited (`sms_send`)
and counts against the token's write budget
(`integration_writes_per_minute`). `status` is `queued`: the provider
took it; `provider_id` is its message id. A provider's refusal is 502.

**Texts handed on to an app.** With `events_url` set on `sms` or
`ntt_cpaas` (and `inbound` on), every text that comes in, from anyone,
also goes to that address as a butter-events-1 batch, as it came and
alongside the usual handling (link codes, answers, comments):

```json
{"type": "butter.events", "hook": "blastfurnace-sms", "note": "…",
 "events": [{"id": "blastfurnace-SM1", "type": "text.received", "time": "2026-12-25T07:00:00.000Z",
   "data": {"id": "SM1", "from": "+819012345678", "to": "+815012345678", "body": "hello", "channel": "rcs"}}]}
```

`channel` is `rcs` or `sms`; delivery reports aren't sent. It is signed
like Standard Webhooks (`webhook-id`, `webhook-timestamp`,
`webhook-signature: v1,<Base64 HMAC-SHA256 of id.timestamp.body, keyed
with the whsec_ secret>`) and carries `Authorization: Bearer
<events_secret>` too. `events_url` is https, or `http://127.0.0.1` /
`http://[::1]` for an app on the same machine; redirects aren't
followed. Batches are kept in the server's database until the app takes
them (any 2xx): a failed try is tried again after 30 seconds, then four
times longer each time, up to 8 tries (about two days), always with the
same `webhook-id` and event ids, so the app can drop repeats.

**Delivery.** When the Bellows nudges someone in a thread or fires a
reminder (outside their quiet hours), and when it sends the daily digest,
it also queues a message for the person's channels. So does an @mention
by anyone but @furnace. The person's `channels` list sets the order
(otherwise the order they linked); with `fallback` (the default) a
message that fails, after three tries for passing errors, goes to the
next linked channel (`fallback_from` names the failed one). Anything
queued in quiet hours waits until they end. A receipt's `purpose` is
`nudge`, `reminder`, `digest`, `mention` or `answer` (the bot answering
the person); `status` is `queued`, `sending`, `sent`, `delivered` and
`read` (where the channel reports it) or `failed` with a `reason`.
Outgoing text passes the secret firewall (redacted). On WhatsApp, a
message to someone who hasn't written in 24 hours goes as the configured
approved template with the text as its one body parameter, or fails over
if none is set.

**Inbound.** A message to a bot is, in order: dropped if seen before (by
the platform's message id), dropped over the per-person limit (12 a
minute), a link code (`BF` and eight letters or digits, anywhere in the
text) which links the sender, ignored from anyone not linked, or, from a
linked person:

- `stop` (or `unlink`): unlinks;
- `done`, `not me`, `snooze` (a day), `snooze 2h` / `90m` / `3d` / `1w`,
  or a Done / Snooze button: answers the person's own nudge or reminder
  the message replies to (other approvals are refused: "approve" gets
  "open Blastfurnace to approve");
- anything else: a comment on the post of the message it replies to (the
  quoted message, or the last one sent to them in three days), under the
  nudge comment when there is one. It passes the secret firewall (refused
  in block mode) and is signed by @furnace, who must be in the space;
  the person must still be a member. Its card:

```json
{"kind": "channel_message", "title": "Aiko via Telegram",
 "fields": [{"label": "Source", "value": "Telegram"}, {"label": "From", "value": "@aiko"}]}
```

The bot answers on the same channel ("Posted to “Glaze test plan”.",
"Snoozed for 2 hours.", "Marked done.").

**Webhooks** are refused unless the path's key matches and, where the
platform signs, the signature does (401 otherwise): Telegram's
`X-Telegram-Bot-Api-Secret-Token`; Discord's `X-Signature-Ed25519` over
`X-Signature-Timestamp` + body with the application's public key (and a
timestamp within 10 minutes); LINE's `x-line-signature`
(Base64 HMAC-SHA256, channel secret); WhatsApp's `X-Hub-Signature-256`
(`sha256=` hex HMAC-SHA256, app secret) and, for Meta's GET check,
`hub.verify_token`; Twilio's `X-Twilio-Signature` (Base64 HMAC-SHA1 of the
public URL and sorted form fields, auth token); email's
`X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256, inbound secret>`.
Each channel is rate-limited (`inbound_per_minute`, then 429). Matrix
isn't called: the server polls `/sync` every 20 seconds.

Only a private chat with the bot counts. What is written in a Telegram
group is ignored, and on Matrix so is any room whose joined members aren't
just the bot and the person; a message due in such a room is `failed` and
goes to the person's next channel.

An email relay posts `{from, text, subject?, to?, in_reply_to?,
message_id?}`; the server posts `{from, to, subject, text, message_id,
reply_to?, headers}` to `send_url`, with `Authorization: Bearer
send_token` when set. Message ids are `<ob_…@blastfurnace>`.

Delivery goes through one engine (`DeliveryEngine` in the server); when
Syrup is present it can take that over.

## Integrations (`integrations`, `rest.writes`, `space_hooks`)

For apps that write into Blastfurnace without a device key of their own:
a mail client sending mail to a space, a monitor raising an alarm, a
script. The signed-event API stays canonical; everything here becomes
ordinary signed events, checked like any other. A guide for app makers is
in [INTEGRATIONS.md](../INTEGRATIONS.md).

**Integration tokens** (`integrations`). A person makes one for an app,
for some of their spaces and some scopes; it is shown once and stored as
a SHA-256 hash. The server makes the token a device of that person,
named `<name> (integration)`, and signs what it writes, like a
connector's.

| Scope | Allows |
|---|---|
| `post` | `POST /v1/spaces/{id}/posts` |
| `comment` | `POST /v1/posts/{id}/comments` |
| `task` | `POST /v1/posts/{id}/tasks`, `POST /v1/spaces/{id}/tasks`, `POST /v1/tasks/{id}/status` |
| `upload` | the upload routes, `/v1/files/uploads…` |
| `read` | `GET /v1/posts/{id}` (the post and its comments) |
| `mail` | `GET /v1/integration/mail`, `POST /v1/integration/mail/{id}`: emails the person asked their mail app for ([mail.asks](mail.md#email-through-a-persons-own-mail-app-mailasks)) |
| `events` | `/v1/integration/events` and `/v1/integration/subscriptions…` ([below](#hearing-what-happens-integrationsevents)) |

**Retrying safely.** `POST /v1/spaces/{id}/posts` and
`POST /v1/posts/{id}/comments` take an `Idempotency-Key` header (1 to 255
visible ASCII characters, such as a mail's Message-ID). The same key from
the same token within a day answers what the first request did, with
`replayed: true`, and writes nothing; with a different body it is `422`;
while the first is still running, `409 busy`. A refused request isn't
remembered, so it can be sent again with its key. A post may be only
`files`, without a title: it is named after the first file.

```json
POST /v1/integrations
{"name": "Butter", "spaces": ["s_…"], "scopes": ["post", "comment", "task", "upload"], "expires": 1830000000000}
→ {"token": "bfit_…",
   "integration": {"id": "it_…", "kind": "token", "name": "Butter", "account": "a_…", "handle": "aiko",
                   "device": "d_…", "spaces": ["s_…"], "scopes": ["comment", "post", "task", "upload"],
                   "created_at": 1797…, "expires_at": 1830000000000, "expired": false,
                   "last_used": null, "revoked": false, "revoked_at": null}}
```

- Every space named must be one the person is in (not as a guest). A
  space admin may keep tokens to admins: `PUT /v1/spaces/{id}/integrations
  {who: "admins"}` (default `members`); `GET` lists the tokens and hooks
  naming the space with the setting. The setting applies when a token is
  made; a space admin may revoke any token naming their space.
- `GET /v1/integrations`: yours, and those naming spaces you're an admin
  of (`mine` marks yours). `DELETE /v1/integrations/{id}` revokes (the
  record stays, `revoked: true`) and signs its device out at once.
  `GET /v1/admin/integrations` and `DELETE /v1/admin/integrations/{id}`
  do the same for every token and hook (server admins and admin keys).
- Tokens and hooks are made only by a person's own session: never with an
  admin key, a connector's or integration's device, or over `/mcp`.
- An integration token reaches `/v1/integration…`, `/v1/files/uploads…`,
  the REST writes and `GET /v1/posts/{id}` only; anything else, `/mcp`
  included, is `403`. Each token, connector or hook may write 60 times a
  minute (`429` with `Retry-After`).
- Creating, revoking and policy changes are in the audit log
  (`integration_token_created`, `integration_token_revoked`,
  `space_hook_created`, `space_hook_deleted`, `integration_policy`).

**REST writes** (`rest.writes`). For an integration token or a
connector's access token (a person's own session is refused with `401`:
apps sign events). Each is the client action of the same name run by the
token's device, so membership, roles, the prompt firewall, card rules and
attachment checks all apply. Errors are `{"error": "forbidden: …"}` with
the usual statuses (`400` invalid, `401` no or dead token, `403` wrong
space or scope, `404` no such post, `429` slow down).

```json
POST /v1/spaces/s_…/posts   Authorization: Bearer bfit_…
{"title": "Invoice from Kim", "body": "…\n\n[Open in Butter](butter://message/12?mid=%3Cabc%40x%3E)",
 "type": "request", "files": ["f_…"],
 "card": {"kind": "mail", "title": "Invoice 41", "fields": [{"label": "From", "value": "Kim"}, {"label": "Open", "value": "butter://message/12"}]}}
→ {"post": "p_…", "event": "e_…", "pending": false, "link": "blastfurnace://post/p_…", "via": "Butter",
   "files": [{"file": {"id": "f_…", "name": "invoice.pdf", "…": "…"}, "event": "e_…"}]}

POST /v1/posts/p_…/comments  {"body": "Kim wrote again", "parent": "c_…", "files": ["f_…"]}
→ {"comment": "c_…", "post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter"}

POST /v1/posts/p_…/tasks     {"title": "Pay Kim", "owner": "aiko", "due": 1797800000000, "priority": 2}
→ {"task": "t_…", "post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter"}

POST /v1/spaces/s_…/tasks    {"title": "Renew the domain", "body": "From Butter", "due": 1797800000000}
→ {"task": "t_…", "post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter"}

POST /v1/tasks/t_…/status    {"status": "done"}   (todo, doing, done or cancelled)

GET /v1/integration
→ {"id": "it_…", "kind": "integration", "integration": "Butter", "account": "a_…", "handle": "aiko", "name": "Aiko",
   "spaces": [{"id": "s_…", "name": "Studio", "role": "owner", "member": true}],
   "scopes": ["comment", "post", "task", "upload"], "expires_at": null}
```

Task fields are those of the `task` action (`title`, `owner` as a handle
or id, `due`/`start` in ms, `status`, `priority` 0 to 3, `labels`,
`milestone`, `depends_on`, `comment`). `files` are `f_` ids of files the
token's account uploaded and hasn't attached anywhere yet; anything else
is refused, so a token can't move a file between spaces. With a
connector's token, the connector's own workspace limit applies.

**Tasks without a post.** A task always hangs off a post: the post is
where its discussion, files and history live, and every replica, Gantt
chart and goal link expects one. `POST /v1/spaces/{id}/tasks` (and the
`task` action with `space` and no `post`) makes a `request` post titled
like the task, then the task on it, in one call. No new op, no migration.

**Who wrote it.** `GET /v1/directory` marks the devices the server signs
for with `via: {kind: connector | integration | space_hook, name}`; their
names end in `(integration)` or `(space hook)` too. Apps show "via Butter"
next to the author on what such a device signed.

Apps needn't read the directory for that: the reads carry the mark on
each post and comment, taken from the directory entry of the device that
signed it. Post cards (`feed`, `lanes`, the `card` of `tree`, `/v1/view/feed`
and `/v1/view/post/{post}`), each comment in `tree` and `/v1/view/post`,
the comment previews in a card's `latest` and a thread's `breadcrumb`, and
post and comment hits of `search` and `find` have

```json
"via": {"kind": "connector" | "integration" | "space_hook", "name": "Butter"}
```

next to `author`. It is left out, not `null`, when a person's own device
signed (even on the account that made the token). A comment a branch
copied keeps its original's mark. Replicas keep the marks from the last
directory read (meta key `device_via`; no migration), and read the
directory once more after an upgrade. Device ids are never reused, so a
mark stays once seen: what a token or hook wrote keeps it after the token
is revoked or the hook deleted.

**Space hooks** (`space_hooks`). An incoming webhook per space, made by a
space admin without a workflow:

```json
POST /v1/space-hooks  {"space": "s_…", "name": "Butter rules", "kind": "post"}
→ {"hook": {"id": "sh_…", "kind": "space_hook", "hook_kind": "post", "space": "s_…", "name": "Butter rules",
            "url": "https://bf.example.com/v1/space-hooks/sh_…", "handle": "aiko", "…": "…"},
   "secret": "…"}
```

`kind` is `post`, `comment` (into `thread`) or `card` (a post that is
mostly its card). The sender signs each delivery:

```
POST /v1/space-hooks/sh_…
X-Blastfurnace-Timestamp: 1797529909
X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256(secret, "1797529909" + "." + body)>

{"title": "Contract from Kim", "body": "Please sign by Friday.",
 "fields": [{"label": "From", "value": "Kim <kim@example.com>"}],
 "links": [{"label": "Open in Butter", "url": "butter://message/7?mid=abc"}],
 "due": 1797800000000, "owner": "aiko"}
→ {"post": "p_…", "task": "t_…", "event": "e_…", "link": "blastfurnace://post/p_…"}
```

A timestamp more than 5 minutes off is refused (`401`), as is a bad
signature; the same signature twice within the window is `409`. Unknown
members, `card` and `actions` are refused: hooks never carry buttons.
Links must be `http(s)` or a scheme in `link_schemes`. The post carries a
`space_hook` card whose first field is `Source: <hook name>`; agents get
its text fenced as untrusted, like Slack's. The hook posts as the space
admin who made it, through a device named `<name> (space hook)`, and stops
when they stop being an admin of the space. It doesn't post as @furnace:
the bot signs only what the server itself makes (forge events, workflows),
and a hook is a person's decision to let a system speak in their space.

Client actions: `integration_tokens {all?}`, `integration_token_create
{name, spaces, scopes, expires?}`, `integration_token_revoke {id}`,
`integration_policy {space, who?}`, `space_hooks {space}`,
`space_hook_create {space, name, kind}`, `space_hook_delete {id}`.
`integration_token_create` and `space_hook_create` are person-only: never
offered over MCP.

### Hearing what happens (`integrations.events`)

The way out that goes with the REST writes, for automation services such
as n8n and Zapier. An integration token with the `events` scope hears of
new activity in its spaces: at an address it subscribes, or by asking.
A connector's token can't.

| Event | When |
|---|---|
| `post` | a new post |
| `comment` | a new reply |
| `task` | a new task |
| `task_done` | a task set to `done` (not one closed by the rules for subtasks) |
| `post_resolved` | a post marked resolved |
| `reaction` | a reaction added to a post or reply |
| `form_submitted` | a form answered |
| `list_item` | a list item added or changed |

```json
POST /v1/integration/subscriptions   Authorization: Bearer bfit_…
{"url": "https://n8n.example.com/webhook/…", "events": ["post", "task_done"], "space": "s_…"}
→ {"id": "is_…", "secret": "…", "events": ["post", "task_done"], "space": "s_…"}
```

Without `space`, every space of the token. The secret is shown once.
`GET /v1/integration/subscriptions` lists the token's own, and
`GET` or `DELETE /v1/integration/subscriptions/{id}` reads or ends one;
they name the address's host, never the whole address. The token's row in
`GET /v1/integrations` carries the same list as `subscriptions`. A token
may have 50.

Each event is POSTed as JSON, signed like an app's webhook:
`X-Blastfurnace-Timestamp` (seconds) and `X-Blastfurnace-Signature:
sha256=<hex HMAC-SHA256(secret, timestamp + "." + body)>`.

```json
{"id": "e_…", "type": "post", "at": 1798302645161, "subscription": "is_…",
 "space": {"id": "s_…", "name": "Studio"},
 "author": {"id": "a_…", "handle": "aiko", "name": "Aiko Tanaka", "agent": false},
 "post": {"id": "p_…", "title": "Kiln is hot", "body": "1200 degrees", "type": "discussion", "state": "open",
          "author": {"id": "a_…", "handle": "aiko", "name": "Aiko Tanaka", "agent": false},
          "link": "blastfurnace://post/p_…"}}
```

There is also `comment {id, body, parent}`, `task {id, title, status,
owner, due, priority, labels}`, `emoji`, or `list {id, name}` with `item
{id, values}`, depending on the type. `id` is the same when a delivery is
repeated, so use it to drop repeats.

- Events arrive in order. A delivery that fails is tried again, up to 8
  times; then the subscription stops (`stopped_at`, `error`). Answer `410`
  to end it. At most 1,000 may wait for one address.
- Addresses follow the rules for every webhook: `https://` on the public
  internet, or what an admin lists in `outbound_lan_allow`.

**Asking instead**, for a receiver the server can't reach:

```json
GET /v1/integration/events?events=post,task&space=s_…&after=<next>&limit=50
→ {"events": […], "next": "1234.5", "more": false}
```

Keep `next` and send it as `after` the next time; `more` says to ask again
at once. Without `after`, the last few events and where to go on from.

A token never hears of what it wrote itself (so an automation can't set
itself off), of an encrypted space, or of a space its maker has left or is
only a guest in. Something deleted before it was sent is not sent.
Subscribing is in the audit log (`integration_subscribed`).

### Dash0 alerts (`space_hooks.dash0`)

A hook of kind `dash0` takes what a
[Dash0 alerting webhook](https://www.dash0.com/docs/integrations/int_alerting_webhook/overview)
sends. In Dash0, set the webhook's URL to the hook's `url` and add the
HTTP header `Authorization` with the value `Bearer <secret>`. Dash0 can't
sign its requests, so whoever learns the secret can post alerts until the
hook is deleted: use `https`, and make a new hook if it leaks.

One post per `data.issue.id`:

| `type` | What happens |
|---|---|
| `alert.ongoing` | A post the first time; later its card changes when something in it did, and reopens when it was done |
| `alert.resolved`, `alert.closed` | The card changes and the post is resolved |
| `alert.superseded`, any other | The card changes; the post stays as it is |

The title is the issue's `summary` and the body its `description`. The
card, of kind `space_hook` (so agents read it as text from outside), has
`Source`, `State`, `Status`, `Dataset`, `Started`, `Check rule`, the
labels, and links to the issue and the check rule when they are web
addresses. `checkrule` and `checkrules` both work, as Dash0's page uses
both. A repeat that changes nothing writes nothing. An issue that ended
before it was ever posted makes no post, and one whose post someone
deleted doesn't come back.

The answer is `{post, link, did: posted|updated|nothing, why?}`. Not
tried against a live Dash0 account yet; its page doesn't say what it does
with an error or whether an issue's id stays the same between reminders.

### FrontierStack alerts (`space_hooks.frontierstack`)

A hook of kind `frontierstack` takes what FrontierStack's alert webhook
sends. Set the webhook's URL to the hook's `url`, and its secret header to
`Authorization: Bearer <secret>`. Several Macs can use the same hook.

```json
{"event": "frontierstack.alert", "status": "problem", "title": "Server down",
 "body": "…", "severity": "critical", "host": "Air", "mac": "3f…",
 "id": "host:…", "name": "db1", "area": "Services",
 "subject": "services|db1.example.com|db1", "reminder": false}
```

`host` is the Mac's name and `mac` tells it from another of the same name.
`subject` names the problem in the same way on every Mac that sees it; one
without a `subject` is that Mac's own, by its `id`. Two places that use the
same private address and name for different machines give the same
`subject`, so the post would name Macs of both.

A FrontierStack from before these fields (its alert has `source`
`FrontierStack` and no `event`) gets one post for its Mac, which asks for
the update and shows the latest alert. The first alert with the fields
resolves it.

| `status` | What happens |
|---|---|
| `problem` | A post the first time. From another Mac, that post says that it reports it too |
| `recovered` | That Mac no longer reports it. The post is resolved once none does |
| `test` | A post |
| anything else | Nothing |

A Mac that goes offline before it says `recovered` keeps the post open. A
`reminder` changes nothing. A problem that comes back within a day reopens
its post; later it gets a new one. A post someone deleted stays away until
the problem is over and happens again.

The answer is `{post, link, did: posted|updated|nothing, why?}`.

## File stores: OneDrive and SharePoint (`files.browse`)

A file store of provider `microsoft` signs in as one person and only reads.
It follows nothing until a space admin chooses a library or folder.

**Connecting.** `POST /v1/files` (`files_connect`) with `{space, provider:
"microsoft", name, config: {client_id, client_secret, tenant, access?}}`
answers `{id, status, sign_in, redirect_uri}`. `tenant` is the Directory
(tenant) ID or a domain of it; without one it is `common`, which a
single-tenant app refuses. `access` is what Microsoft is asked for:

| `access` | Delegated scopes | Reaches |
| --- | --- | --- |
| `sharepoint` (default) | `offline_access Sites.Read.All` | Every site, library and OneDrive the person who signed in can open |
| `selected` | `offline_access Sites.Selected` | Only sites a SharePoint admin granted this app, and the person can open. Microsoft has no site search for it: paste an address |
| `onedrive` | `offline_access Files.Read` | The person's own OneDrive |

Sign-in uses PKCE and a state signed for the admin who asked. After it
the status is `choose a folder`.

**Looking around.** `POST /v1/files/{id}/browse` (`files_browse`), space
admins on their own device, `{site?, drive?, folder?, query?, url?, next?}`
answers `{items: [{id, name, kind, url, drive?, site?, size?, modified?,
by?}], next?, note?}`. `kind` is `site`, `library`, `folder` or `file`.

- With nothing: "My files" (a `library`: the OneDrive of whoever signed
  in, shown only to them), then the sites the account can see.
- `site`: its libraries. `drive` (a library's id), and `folder`: what is
  in it. `query` searches the sites, or the library or folder given.
- `url`: a SharePoint address pasted from a browser, for a site, library or
  folder. The answer has that one row. A folder's `drive` is its library.
  Sharing links (`/:f:/s/…`) may be refused by Microsoft; the address the
  browser shows after opening one works.
- `next` is opaque, and good for that connection and person only.

**Choosing.** `POST /v1/files/{id}/choose` (`files_choose`), the same
people, `{drive, folder? | url, confirm?}`. Without `confirm: true`
nothing changes and the answer says what following it would mean:

```json
{"signed_in_as": "Aiko M.", "files": 214, "readers": 12,
 "readable": {"by": {"space": "s_…", "space_name": "Launch", "count": 11,
   "people": ["aiko"], "guests": [], "agents": [], "server": ["mori"]},
   "what": ["the name, folder, link, …"]},
 "following": {"kind": "folder", "name": "Specs", "url": "https://…", "drive": "b!…", "folder": "01…"},
 "warning": "Blastfurnace reads as Aiko M. …", "replaces": null, "confirmed": false}
```

`files` is a count; with `truncated: true` counting stopped there.
`readers` counts people: the space's members and guests, and the server's
Maesters and admins, who can read every shelf. With `confirm: true` the
choice is kept, the answer has no `files`, and reading starts. Choosing
again takes the old choice's cards out first.

**Whose permissions.** The cards and text are readable by everyone in the
space, now and later, whether or not SharePoint would let them open the
file. SharePoint's permissions are those of the person who signed in, and
are not checked again for each reader. `warning` says so; an app shows it
before it sends `confirm: true`.

**Following.** The whole library or folder with its subfolders, through
Graph's delta query: after the first listing only changes are fetched,
every 30 minutes or on `files_sync`. Renames, moves and deletions are
followed. When Microsoft forgets the delta link (410) everything is listed
again. Each file is a card in the Library under `Files/`, with the first
16,384 characters of the text of txt, md, csv, docx, xlsx and pptx files up
to 20 MB. PDFs and older Office files get a card without text. `files_sync` answers within 25
seconds, or `{running: true, status}` while a long listing goes on.

A connection keeps at most 2,000 cards, the newest files first (fewer when
the Library is nearly full), and keeps track of 100,000 files and folders.

**`GET /v1/files`** (`files`) adds to each store: `browse` (it chooses by
name), `following`, `signed_in_as`, `notes` (every limit reached and
anything left unread, in words) and `problem` (why it needs sign-in).
`status` is `choose a folder`, `needs sign-in`, `waiting`, `error: …`, or a
count such as `2000 files; limit reached: only the 2000 newest of 5120
files are kept; …`.

Connections made with `drive` (a path such as `/sites/{site-id}/drive`) or
`folder`, as before this feature, still list that one folder, without text
or subfolders, until someone chooses with `files_choose`.

**Files on posts.** `POST /v1/files/search` (`files_search`) `{query?,
space?, source?, limit?}` finds files by name, folder and who changed them,
in stores of spaces the caller is in. Each has a `card` (kind `file_link`)
for `post` or `comment`. `POST /v1/files/{id}/attach` `{file, target,
copy?}` answers `{card, name, url, file?}`; the action `files_attach`
signs a comment with it. With `copy: true` the server fetches the file as
it is now and keeps it like an upload by the caller, under the upload limit,
and the client signs the `attach`. A store's files go only on posts in its
own space. Guests and agents attach links, not copies.

A development build (never a release) takes `base`, an
`http://127.0.0.1:<port>` address, in `config` to stand in for both
Microsoft's sign-in (`{base}/{tenant}/oauth2/v2.0/…`) and Graph
(`{base}/v1.0/…`).
