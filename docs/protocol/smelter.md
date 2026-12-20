# Importing history: the Smelter

Imports from Slack, Discord, Jira, Asana, Trello, Kintone and others.
Part of the [protocol reference](README.md).

## Importing history: the Smelter (`smelter`)

The Smelter moves a team's history into Blastfurnace: a Slack workspace
export, a Discord server's export, or the issues of Jira, Asana, Trello, monday.com, Linear, ClickUp, Kintone
and Basecamp, through their API (the same clients the live connectors
use, reading the whole history) or an export file.

| Route | |
|---|---|
| `POST /v1/smelter/uploads` (raw bytes) | space admins and server admins; the first piece of a file → `{upload, size}`. Each request stays under the server's upload limit; a file may be up to 2 GiB. Uploads are deleted after a day; five per person at a time |
| `POST /v1/smelter/uploads/{id}?offset=N` (raw bytes) | the next piece; `offset` is the bytes sent so far (a piece sent twice is taken once) |
| `DELETE /v1/smelter/uploads/{id}` | |
| `POST /v1/smelter/preview {source, space?, file?, token?, project?, connection?, email?, site?, key?, account?, team_url?, mapping?}` | reads the source and plans; writes nothing. See below |
| `POST /v1/smelter/import {…the same}` | starts a background job → `{job, state: "queued"}` |
| `GET /v1/smelter/jobs` | your imports (server admins: everyone's), newest first |
| `GET /v1/smelter/jobs/{id}` | `{id, account, source, request, state, counts, notes, errors, error, created_at, updated_at, finished_at}`; `state` is `queued`, `running`, `done`, `failed` or `cancelled`. `notes` says what was left out and why |
| `POST /v1/smelter/jobs/{id}/cancel` | stops it after the current batch; what it wrote stays |

`source` is `slack`, `discord`, `jira`, `asana`, `trello`, `monday`,
`linear`, `clickup`, `kintone` or `basecamp`. The data comes from one of:

- `file`: an upload id (`up_…`), or for server admins an absolute path to
  a regular file on the server. Slack: the workspace export ZIP. Discord:
  DiscordChatExporter's JSON, one channel's file or a ZIP of them (with
  the media folder or without). Trello:
  the board's JSON. Jira, Asana, Linear, ClickUp, monday.com: their CSV
  (a ZIP holding one is read too). Basecamp's export is web pages, so
  Basecamp imports through the API only.
- `token` (with `project`, and for Jira `email` and `site`, for Trello
  `key`, as for `connect_tool`), or `connection`: an existing tongs or
  Basecamp connection whose stored token to use (its space is the default
  space). Basecamp without a connection takes `token` and `account` (the
  number in its address).

`team_url` (`https://acme.slack.com`) lets Slack imports link back to
each message. The `smelter_upload {local_file}` client action uploads in
900 KiB pieces; `smelter_preview` and `smelter_import` take `local_file`
and upload it first.

The preview answers:

```json
{
  "source": "slack",
  "counts": {"containers": 1, "items": 2, "tasks": 0, "comments": 1, "people": 3,
             "people_matched": 2, "reactions": 1, "files": 1, "already_imported": 0},
  "spaces": [{"container": {"id": "C1", "name": "launch", "kind": "channel", "items": 2},
              "target": {"new": true, "name": "launch"}}],
  "people": [{"id": "U2", "name": "Ken Ito", "email": null, "account": "a_…", "handle": "ken", "matched_by": "handle"},
             {"id": "U3", "name": "Mia Chen", "email": null, "account": null, "handle": null, "matched_by": null}],
  "statuses": [{"status": "In Progress", "task": "doing", "items": 3}],
  "warnings": [],
  "problems": [],
  "ready": true
}
```

A `target` is `{space, name, as_label, furnace}` (an existing space;
`as_label` puts the container's name on each task's labels; `furnace` says
whether @furnace is in it), `{new: true, name}` (a closed space the
import makes, server admins only), `{skip: true}` or `{missing: true}`.
Containers are Slack channels (`channel`, `private channel`), Jira,
Asana and Basecamp projects, Trello and monday.com boards, Linear teams
and ClickUp lists. By default: everything goes into `space` when given
(several projects become labels there); otherwise each container into a
space of the same name the person administers, else a new space (server
admins), else it is `missing`. A second import uses the spaces the first
one made. `problems` lists what stops an import (a missing space,
@furnace not in a space); the client action `smelter_import` adds
@furnace to `space` and to spaces named in `mapping` first.

`mapping` overrides the plan: `spaces: {container id or name: space id |
"new" | "skip"}`, `people: {person id, name or email: handle or account id
| "" (keep as text)}`, `statuses: {source status: todo|doing|done|cancelled}`,
`add_members` (default true: matched people join spaces the import makes).
People are matched to accounts by email (Slack people linked to an
account), then by an exact, unique name, then by their source username as
a handle; agents never.

**What is written.** Each Slack message, issue, card, task, item, to-do
or Basecamp message becomes a post signed by @furnace: Discussion for
messages, Request for tracked items. Thread replies and comments become
comments on it, signed by @furnace too. Every one carries a card:

```json
{
  "kind": "imported",
  "title": "Imported from Jira: OPS-7",
  "fields": [
    {"label": "Source", "value": "Jira Operations"},
    {"label": "Original author", "value": "Aiko Tanaka (@aiko)"},
    {"label": "Original date", "value": "2024-02-13 10:15 UTC"},
    {"label": "Link", "value": "https://acme.atlassian.net/browse/OPS-7"},
    {"label": "Key", "value": "OPS-7"},
    {"label": "Status", "value": "In Progress"},
    {"label": "Assignee", "value": "Ken Ito"}
  ]
}
```

Fields are present only when known (Key, Status and Assignee on tracked
items). A comment's card has the title `Comment from Slack` and Source,
Original author, Original date and Link. Cards have no buttons. Events
carry the time of the import; the original time is in the card and in
the body's last line (`*Imported from Slack: posted by Aiko (@aiko) in
#launch on 2023-11-14 22:15 UTC.*`; a comment ends `*— Mia Chen on Slack,
2023-11-15 23:13 UTC*`). Files and attachments are links in the body
(Slack's permalink, never `url_private`, whose `?t=` is a credential).
Slack reactions with a common emoji are added once by @furnace.

A tracked item also gets a task: its title, status (mapped as the
preview showed; done and cancelled resolve the post), owner (the
assignee when they matched an account that is a member of the space;
otherwise the body says "Assigned in Jira to …"), due date (noon UTC),
priority (Urgent, Highest, Critical, Blocker 3; High 2; Medium, Normal 1;
others 0) and up to 20 labels: the item's own, and its list, sprint,
cycle, epic, section, group or project as `kind:name`.

From Jira's and Linear's APIs, and Linear's CSV, the task is also placed as
their live connections place it
([integrations.md](integrations.md#project-tools-tongs)): in its sprint or
cycle, under its epic, project or parent issue, with its fields, estimate
and custom status, and Linear's projects are imported as epics. A status's
category is the tool's own unless `mapping` says otherwise. Linear's CSV
gives a cycle no id (it's matched by team and number), doesn't say whether
it's finished (it is past its end), and has only a project's id and name
and a status's name, so those epics start as to-dos and statuses as the
built-in ones until a connection fills them in. A project of several
teams that go to different spaces is imported once; in the other spaces its
issues name it in their Project field. A connection made later
goes on with the same sprints, epics, fields and statuses.

**The import map.** `srv_smelter_map` keeps `(source, scope, kind, old
id) → space, post, comment, task, job` (kinds `container`, `item`,
`comment`; old keys such as `OPS-7` and a hash of each comment's text
beside them). Running an import again skips every id it has; new
comments on old items are added. Items a live connector already posted
(tongs `tg_item`, Slack `slack_post`, Basecamp `bc_todo`/`bc_message`
links) are skipped and mapped. The other way round, a tongs or Basecamp
connection made later, or the Slack bridge, looks in the map before
posting: an imported item is linked and carries on (its card becomes the
live one), and an imported comment is known by id or by its text, so
nothing is posted twice. Ids are the tool's own (Jira's issue id, Trello's
card id, Asana's task gid, ClickUp's task id, Slack's `channel:ts`,
Basecamp's `todo:1`); Linear's CSV has only the identifier (`ENG-12`),
which matches the live item's key.

**Limits and safety.** Archives are read in memory, an entry at a time;
an archive is refused whole when an entry's name could leave its folder
(`..`, an absolute path, a drive letter, a backslash, a control
character), when it is encrypted or ZIP64, packed other than stored or
deflate, an entry unpacks to more than 64 MiB or everything to more than
1 GiB, an entry over 1 MiB is packed more than 200 to 1, or a size or CRC
doesn't match. CSV and JSON files are read up to 256 MiB, and an import
takes up to 200,000 items. Text passes the secret firewall on the way in
(redacted unless the firewall is off or only warns). Tokens given for an
import are used for that import only and never stored (jobs keep the
request without them). One import writes at a time; each person may have
three waiting or running.

### Kintone

A whole app, over its API or from its CSV export, mapped as a live
connection maps it ([integrations.md](integrations.md#kintone-tongskintone)).
`mapping` also takes `fields: {title_field, body_field?, assignee_field?,
due_field?}`; the connection's own mapping, or a guess, is used without it.
The preview adds `fields: [{code, label, type}]`, `suggested`, `mapped` (the
one in use), and `readers` and `agents` on each target space.

- **API**: `site`, `project` and `token`, or `connection`. Records are read
  500 at a time by id, so their number has no limit but the import's
  200,000. `View records` is the one permission needed.
- **Comments** cost a request or more per record, so the preview doesn't
  count them and imports of an app use at most 4,000 requests a day for
  them, of the app's 10,000. `notes` says how many records are left; import
  again the next day and those go first.
- **Attachments** are downloaded one at a time and attached to the post when
  they are under the server's upload limit and of a type it keeps.
  `counts.files` were attached, `counts.files_skipped` weren't; their names
  are in the post. Running the import again tries those again.
- **People** are matched by login name (an email address often is one), then
  as everywhere.
- **CSV**: "Export to file", in UTF-8 or Shift_JIS, with the Record number
  column; its comments file can be put in one ZIP with it. The file doesn't
  say which app it is from, so `site` and `project` are needed too: they
  make the ids the API's own, so a connection made later goes on with the
  same posts. Field types are read from a connection to the app if there is
  one, else guessed from names and values. Rows of one record are put back
  together; the file doesn't say which column is in which table, so they
  are shown as one. Times are read as the service's own zone. Codes are the
  fields' names.
- **Not imported**: space threads, people's timelines and messages (no API
  reads them), related records, views, graphs, permissions, the process's
  history and a record's earlier versions. Finished records come, resolved.

Records deleted in Kintone before an import aren't known to it.

### Discord

A Discord import reads the JSON that DiscordChatExporter writes, one file
per channel or thread: `{guild, channel: {id, type, categoryId, category,
name, topic}, messages: [{id, type, timestamp, isPinned, content, author:
{id, name, nickname, roles}, attachments, embeds, reactions, mentions,
reference}]}`. Ids are `channel:message`, the scope is the guild's id.

- **Channels** (text, announcement, a voice channel's chat, a forum, a
  direct message) are containers (`channel`, `announcement channel`,
  `voice channel chat`, `forum`, `direct message`), each a space of its
  own, named after the channel; when two share a name, `category /
  channel`. A thread's parent with no file of its own (a forum: forums
  themselves can't be exported) is a `forum`.
- **Messages** (`Default`, `Reply`, and other kinds with text) are posts;
  joins, boosts, pin notices, thread notices, calls and stage events are
  left out (counted in `warnings`). A **reply** (`reference.messageId` in
  the same channel) is a comment on the post its message is in, so a
  conversation is one thread.
- **Threads**: a thread whose id is a message's (started from it) adds
  its messages as comments on that message's post; any other thread (every
  forum post) is a post titled with the thread's name, its first message
  the body, the rest comments, labelled `thread:name`; its id is
  `parent:thread:id`.
- **Text**: mentions become bold names (`<@id>`, `<@&role>`, `<#channel>`
  and DiscordChatExporter's `@nickname`), a server's own emoji `:name:`,
  and every other `@` (`@everyone`, `@here`) gets a word joiner (U+2060)
  after it, so imported text mentions no one here.
- **Attachments**: a link on Discord's CDN keeps its path without the
  query (its `ex`, `is`, `hm` signature); a file in the export is named
  with its path in the export ("photo.png (in the export at
  export_Files/photo-1A2B.png)") and attached to its post or comment
  (`attach`, signed by @furnace) when it is at most 25 MiB and the
  export's attached files at most 512 MiB in all; nothing is downloaded.
  `counts.files` says how many were attached.
- **Embeds** are `Embed` facts on the imported card (title, description,
  up to five fields, link); on a comment, quoted lines.
- **Reactions** with a standard emoji are added; a server's own emoji
  (with an id) are left out. A **pinned** message's post is pinned in its
  space (feature `pins`).
- **People**: the author's server nickname is their name and their
  username the handle to match.
- **Roles** become custom roles (feature `roles`) in each space the
  import writes to where @furnace manages roles (the spaces it makes):
  the same name and colour, ranked in Discord's order (positions 1, 2, …),
  id from the name and the end of Discord's id (`moderator-000001`), held
  by the matched people who are members. An export has no permission
  bits, so they start with none; a space admin grants them. The preview
  lists them, `roles: [{id, name, color, position, members: [{id, name,
  account, handle}]}]`, highest first, and an import also keeps them in
  `srv_smelter_roles (source, scope, role, name, color, position, members,
  job)`. `counts` adds `roles` and `pinned`.

**A data package** (Discord's Settings ▸ Data & Privacy ▸ Request
data, as its ZIP) is recognised by `messages/c<id>/channel.json`. Each
channel folder has `channel.json` (`{id, type: "DM" | "GROUP_DM" | 1 |
3 | …, name?, recipients: [ids], guild?}`) and `messages.json`
(`[{ID, Timestamp, Contents, Attachments}]`, attachments a space-separated
list of links) or, in older packages, `messages.csv` with those columns;
`messages/index.json` names channels (`"Direct Message with name#0"`), and
`account/user.json` (`{id, username, global_name}`) says whose it is. Only
direct and group messages are read (a server channel has only the
person's own messages; `warnings` says how many were left out). The
person (the bundle's owner) is the importer; the others are people to
match by username. Each conversation is a `dm` container and becomes a
direct message here with the importer and the matched people, the one
there already (with exactly them and @furnace) or a new one; the preview
shows `target: {dm: true, name, members, space, new}`. Each message is a
post by the importer (the imported card says so), its link
`https://discord.com/channels/@me/<channel>/<message>`, ids
`channel:message`, the scope `package:<user id>`. A file beside the
messages (`messages/c<id>/<name>`) is attached. Anyone who isn't an agent
may upload and import their own package; other exports still need an
admin.

