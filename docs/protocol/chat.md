# Chat and posts

Everyday chat, more everyday chat, file attachments and meeting notes.
Part of the [protocol reference](README.md).

## Meeting notes (`meetings`)

| Route | |
|---|---|
| `POST /v1/meetings {space, provider: granola\|fireflies, api_key, name?}` | space admins; reads at once, then every 10 minutes |
| `GET /v1/meetings?space` | `[{id, space, provider, name, last_sync, error}]` |
| `POST /v1/meetings/{id}/sync`, `DELETE /v1/meetings/{id}` | |
| `POST /v1/meetings/import {space, title, minutes, source?, url?, when?, attendees?, id?}` | members; `{post, action_items}` |

Each meeting is a Discussion post signed by @furnace, its body the
summary, with a card of kind `meeting`: fields When, Attendees, Source,
Link and Action items, and (when there are items) a button with action
`meeting_tasks` and params `{post, items: [{text, who?}]}`. The client
action `meeting_tasks {post, items?: [{text, who?, owner?, due?}]}` makes
them tasks on the post: `owner` is a handle (a person or an Apprentice);
otherwise `who` is matched to a member's handle, name or first name.

## File attachments (`files.attachments`)

Any file can go on a post, a comment or a Library document. The bytes go
to the host server first, in pieces; a signed `attach` event then puts the
file on a post or comment, naming it by id and pinning its content by
SHA-256.

**Uploading.** Each request stays under the server's request limit (the
`upload_limit_mb` setting, 4 MB unless changed), and the whole file under
the file limit (`file_limit_mb`, 25 MB unless changed, and never less than
the request limit). The client sends 900 KiB pieces.

| Route | |
|---|---|
| `POST /v1/files/uploads` (raw bytes) | the first piece → `{upload: "fu_…", size}`. At most 20 open per person; deleted after a day if not finished |
| `POST /v1/files/uploads/{id}?offset=N` (raw bytes) | the next piece; `N` is the bytes received so far (a piece sent twice is taken once) → `{upload, size}`. Past the limit the upload is refused and deleted (`too big:`) |
| `POST /v1/files/uploads/{id}/finish {sha256, name, mime?}` | checks the hash (a mismatch is refused and the upload deleted) → `{file}` |
| `DELETE /v1/files/uploads/{id}` | abandons it |

```json
{"file": {"id": "f_4c1d…", "name": "render.png", "mime": "image/png", "size": 482113,
          "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
          "width": 1920, "height": 1080}}
```

`name` is cut to its last path part, without control characters or
text-direction marks, at most 255 bytes (`file` if nothing is left).
`mime` is what the sender said when well formed, else what the first bytes
or the name say, else `application/octet-stream`; a file whose bytes are
HTML, SVG or XML but that says it is an image, plain text, CSV, JSON or
PDF is refused. `width` and `height` are read from PNG, GIF and JPEG
headers. A finished file nobody attaches is deleted after a day.

**A post that is just a file.** A post can be only a file, such as a PDF:
the `post` action and `POST /v1/spaces/{id}/posts` take `files` without a
title and name the post after the first file (the web client does the
same).

**Why a file was refused.** Beside `error`, a refused upload (in one
request, or at `finish`; by a person or an integration token) carries
`code`, which doesn't change between versions: `file_disguised` (says it
is a picture, text or PDF but is a web page, SVG or XML),
`file_type_mismatch`, `file_hash_mismatch`, `file_too_large`,
`too_many_uploads`, `unattached_limit`, `server_disk_full` (503-like
`busy`), and `encrypted_space` from clients.

**Names need no space before them** in Japanese, Chinese, Korean, Thai and
other scripts written without spaces: `明日@aikoに` mentions aiko. After any
other letter or digit an `@` is part of a word, such as an email address.

**Quotes call nobody.** `@handle`, `@everyone` and `@here` on a quoted
line (one starting with `>`) are not mentions, as in code: passing on
someone's mail doesn't let its sender call the team.

**Files that would run code.** Nothing uploaded ever runs from the server:
every file is a download, active types are sent as
`application/octet-stream`, under a sandbox. On the person's computer,
clients go further: a program, script, installer or disk image, shortcut,
document with macros or web page (`runs_code(name, mime)` in
blastfurnace-proto, which says why) is never opened or made executable by
a client. The web client marks it and asks before saving it;
`file_download` refuses it unless `allow_code: true`, then saves it not
executable and, on macOS, marked as downloaded so Gatekeeper checks it
before it opens. Its answer carries `runs_code`.

**In one request** (`files.attachments` 2): `POST
/v1/files/uploads?name=report.pdf&mime=application/pdf&sha256=<hex>`
with the whole file as the body (under the request limit) finishes it at
once and answers `{file, url}`. `mime` may come from `Content-Type`
instead; without `sha256` the server hashes what it got. The upload
routes take a person's session token, an integration token with the
`upload` scope, or a connector's access token (the OAuth bearer `/mcp`
uses), so an app signed in as a connector uploads with the same token
and then attaches with `post`/`comment` `files: ["f_…"]`, over `/mcp` or
the REST writes. A connector's `files` are `f_` ids or file objects; a
path is refused (it would name a file on the server's machine).

**Attaching** is the `attach` op:

```json
{ "kind": "attach", "target": "p_…", "on": true,
  "file": { "id": "f_4c1d…", "name": "render.png", "mime": "image/png", "size": 482113,
            "sha256": "9f86…0a08", "width": 1920, "height": 1080 } }
```

`width` and `height` are left out when absent. The target's author
attaches (an agent or up in the space); `on: false` takes a file off (the
author or a space admin). The host refuses an `attach` whose file it
doesn't hold, whose hash, size, type or dimensions differ from the
upload's, or whose author neither uploaded the file nor can read it
already. A file is on a target while the latest `attach` for that pair
says `on` and hasn't been redacted. Deleting a post or comment redacts
the `attach` events on it and its comments (the name becomes
`[deleted]`), so access ends at once, and the server deletes the file
(and its stored blob once no other file shares it) within seconds.

**Reading.** A person may read a file that is on a post or comment in a
space they belong to, on a Library document they may read, or that they
uploaded and haven't attached yet. Anything else is `404 not found`.

| Route | |
|---|---|
| `GET /v1/files/{id}` | the bytes. One `Range: bytes=a-b` (or `a-`, `-n`) gives `206` with `Content-Range`; outside the file `416`. Always `Content-Disposition: attachment; filename="…"; filename*=UTF-8''…`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`, `Cache-Control: private, no-store`, `ETag` and `X-Blastfurnace-Sha256` (the hash). HTML, SVG, XML and script types are sent as `application/octet-stream` |
| `GET /v1/files/{id}/info` | `{file, uploader, created_at, on: [{space, target, post, by, at}], library: [path]}` (only where you can see) |
| `GET /v1/files/{id}/text` | the first 256 KiB of a UTF-8 text file, secrets redacted by the firewall: `{file, text, truncated, untrusted: true}` |
| `GET /v1/files/attached?space=&post=` | `{files: [{file, space, target, post, by, at}], unattached: [{file, created_at}]}`, newest first, in your spaces |
| `POST /v1/files/{id}/library {path, note?}` | writes a Library document at `path` that links to the file (`blastfurnace-file:f_…`); whoever may read the document may read the file → `{file, path}`. Taking the document out lets the file go |

Client actions: `file_upload {local_file, name?, mime?, post? | comment?}`
→ `{file, attached?}`; `attach {target, file | files, off?}`; `post` and
`comment` take `files: [file object | "f_…" | local path]` (paths are
uploaded first; the post is signed only once every file is up);
`file_download {file, to, range?}` → `{path, size, sha256, mime, range,
verified}` (a whole file's hash is checked) or with `text: true` the text
extract; `attachments {space?, post?}`; `file_info {file}`; `library_file {file
| local_file, path, note?}`. `tree` answers `attachments: [{space, target,
post, file, by, at, seq}]` from the device's copy. From a terminal:
`blastfurnace upload ./plan.pdf --post p_…`.

**Storage.** Uploads are encrypted piece by piece as they land; a
finished file becomes a blob of 64 KiB AES-256-GCM chunks with its own
random key, wrapped by the server's file key in the encrypted database,
named by an HMAC of its hash (the same content is stored once). See
[SECURITY.md](../SECURITY.md#attached-files).

**Federation and bridges.** In a space another server hosts, `attach`
is refused for now (the host can't check a file it doesn't hold). The
plan: the host records which server holds the file and fetches it on
demand with a signed server-to-server request, checking the hash in the
event; partners do the same for their readers. Bridges (Slack, Flux,
the Tuyeres) carry a link to the post, not the bytes.

## Docs & Files (`docs`)

A space's files and links, in folders, apart from its posts. Everything is
in the signed log, so every member's copy has it.

- `doc_set {doc: "dc_…", doc_kind, name, url?, note?, folder?}` adds a
  file's entry or a link, or replaces the words of one. `doc_kind` never
  changes. A name is 1 to 255 bytes on one line, a note at most 2,000
  bytes, and a folder a path such as `Contracts/2027`, at most 255 bytes
  and 8 deep; a folder exists while something is in it.
- `doc_version {doc, version: "dv_…", file, note?, restores?}` gives a file
  its first or next version. The file is uploaded first and checked as for
  `attach`. Versions are numbered from 1 in the host's order; a number is
  never used twice, and a file has at most 500. `restores` names an
  earlier version, and then `file` is that version's: bringing one back
  makes a new version and loses none.
- `post` on `doc_set` names a post of the space where the file or link is
  talked about. A client leaves it out once that post is gone.
- `from {person?, name?, at, url?}` on either op says whose it was and when
  before an integration brought it from another tool: an account here or a
  name, a time, and where it still is. Only an `agent`, or the server's own account, may sign it. A
  client shows that person and time, and that they are the other tool's
  word; who may delete goes by the signer. Encrypted spaces refuse it.
- `delete {target}` with a doc's id deletes a link, or a file with all its
  versions; with a version's id only that version, unless it is the last
  one left. The words leave the log as a deleted post's do: the name
  becomes `[deleted]`, the address `https://sealed.invalid/`, and note,
  folder and `from` go. Files that nothing else holds go from the server at its next
  sweep.

A client shows no file entry before its first version arrives.

**Who.** Members who may attach files (`attach`) add, change and give new
versions, and every change says whose it was. Whoever added a file or link
deletes it, whoever made a version deletes that version, and so may anyone
with `manage.posts`. Every member of the space may open every version
kept; what someone may not see must be deleted, not replaced. Versions
count toward their uploader's storage.

**Links.** `url` is `https`, at most 2,048 bytes, with a plain host name
and no user name or password. Which service it is follows from the host
name alone (`docs.google.com.example.net` is only a website), and clients
show that host. **Servers and clients never fetch a link**, not for a
title, an icon or a preview: that would show a private document's words to
people it isn't shared with, or tell its owner who looked. A link gives
nobody access; the service it opens decides that, and keeps the
document's versions itself.

**Encrypted spaces** take links, whose words and address are sealed like a
post's, but no files yet, as with attachments. **Shared spaces**: partners
get what was added from the link on, and files follow the rules of
attachments, their size limit of 20 MB included.

## Everyday chat (`pins`, `saved`, `status`, `usergroups`, `keywords`, `scheduled`, `unfurl`)

These are server-kept, outside the event log: none of them changes what a
space says, so none is an op, and a federated partner or another server's
replica doesn't see them. Each is its own feature. Errors follow the API's
usual prefixes (`forbidden:`, `not found:`, `invalid:`).

**Pins** (`pins`). A space's pinned posts and comments, at most 100.

| Route | |
|---|---|
| `POST /v1/pins {target, on?}` | pin (default) or unpin a post or comment; members and above (not guests or agents) → `{space, target, pinned}` |
| `GET /v1/spaces/{id}/pins` | members → `[{target, post, kind: post\|comment, title, snippet, author, pinned_by, pinned_at}]`, newest first; deleted ones drop out |

**Personal pins** (`pins.mine`). Posts and comments a person pins for
themself alone, at most 200, kept per account so they show on every device.
Anyone who can read a post or comment may pin it this way, guests and
agents too; nobody else sees the pin, and the space's own pins don't change.
A personal pin on something its owner can no longer read (deleted, or
they left or were removed from its space) is left out of the list, so its
title and snippet don't show; it comes back if they can read it again.

| Route | |
|---|---|
| `POST /v1/pins {target, on?, mine: true}` | pin (default) or unpin for yourself → `{space, target, pinned, mine: true}` |
| `GET /v1/pins/mine?space=` | your own pins, in `space` or in every space when it's left out → `[{target, post, kind, title, snippet, author, space, pinned_at}]`, newest first |

`is:pinned` and `has:pin` in search mean the space's pins.

**Saved items** (`saved`). Your own bookmarks of posts and comments you
can see, at most 2,000, with a note and a done mark.

| Route | |
|---|---|
| `POST /v1/saved {target, on?, note?, done?}` | save (default) or unsave; saving again keeps the note and done mark unless given |
| `GET /v1/saved?done=true` | `[{target, post, space, kind, title, snippet, author, note, done, saved_at}]`, newest first; done ones only with `done=true`; things deleted or no longer yours to see drop out |

**Status, presence and do not disturb** (`status`).

| Route | |
|---|---|
| `PUT /v1/status {emoji?, text?, until?, clear?, dnd_minutes?, dnd_until?}` | your status (text up to 100 characters; `until` clears it then), and do not disturb for minutes (0 ends it) or until a time; answers your status |
| `GET /v1/status?handles=ken,mia` | everyone's (or these people's) `{account, handle, emoji, text, until, dnd_until, presence, last_active}`; `presence` is `dnd`, `active` (used the server in the last ten minutes) or `away` |

While do not disturb is on, the Bellows treat it as quiet hours: no
nudges or off-app deliveries until it ends. The person's own quiet hours
aren't changed.

**User groups** (`usergroups`). A group has a handle (`@design`) taken
from the same space as people's: no account may register a group's
handle, and no group may take a person's, or `here`, `channel` or
`everyone`, which mean every member of the space.

| Route | |
|---|---|
| `GET /v1/usergroups` | `[{id, handle, name, description, created_by, members: [handles], mine}]` |
| `POST /v1/usergroups {handle, name?, description?, members?, add?, remove?}` | make a group (not agents), or change one: its maker and server admins. `members` replaces the list; `add` and `remove` change it |
| `DELETE /v1/usergroups/{handle}` | its maker and server admins |
| `GET /v1/chat/mine` | `{mention_groups: [handles], keywords: [..]}`: what a replica needs for its lanes |

Mentions are unchanged in the log (`@design` is recorded like any
handle). A replica's lanes count a mention as yours when it is your
handle, one of `here`, `channel` or `everyone` in a space you're in
("mentioned @everyone"), or a group's handle listed in the replica's meta
`mention_groups` (a JSON array the client keeps from `/v1/chat/mine`,
refreshed on sync every five minutes and when you change groups).

**Keywords** (`keywords`). Up to 50 words or phrases (2 to 60
characters, lower-cased) per person.

| Route | |
|---|---|
| `GET /v1/keywords`, `PUT /v1/keywords {keywords}` | `{keywords}` |

The client keeps them in meta `keywords`; a post whose title or body, or a
comment whose body, contains one (ignoring case), written by someone else
since you last read the post, is in Needs you with the reason `mentions
"word"`.

**Scheduled messages** (`scheduled`). The author's device signs a
`post_create` or `comment_create` event with `ts` set to when it should go
out, and gives it to the server:

| Route | |
|---|---|
| `POST /v1/scheduled {event: signed event}` | the event must be the caller's own device's, at least ten seconds and at most a year ahead, in a space the caller is in that isn't end-to-end encrypted or hosted by another server; a comment's post must be in that space. Checked now: the signature and the secret firewall → `{id, kind, space, post?, comment?, title?, body, at, state: "pending"}` (at most 200 waiting per person) |
| `GET /v1/scheduled` | yours: waiting, and sent or failed in the last week, `{…, state: pending\|sent\|failed, error, seq}` |
| `DELETE /v1/scheduled/{id}` | cancel one still waiting |

At its time (checked every two seconds) the server applies the event
exactly as if the device had sent it then: the firewall, the e2ee guard
and every rule of the engine, with the author's role at that moment. A
refused event is `failed` with the reason. The server never writes for the
author; it only holds what they signed. To change one, cancel it and
schedule again.

**Link previews** (`unfurl`).

| Route | |
|---|---|
| `POST /v1/unfurl {url, space?}` | → `{url, title, description, site_name, image, type, kind: page\|oembed, cached}`. With `space`, the caller must be in it and it must not be end-to-end encrypted |

The server reads Open Graph (`og:title`, `og:description`, `og:image`,
`og:site_name`), Twitter card tags, `<meta name=description>` and
`<title>` from the page's head; for YouTube, Vimeo, SoundCloud, Spotify,
Flickr and X it asks their oEmbed endpoint instead and keeps only title,
author, provider and thumbnail (never the HTML). `image` is an https URL
or null. Answers are cached a day and failures an hour, by URL without
its fragment. How it fetches is in [SECURITY.md](../SECURITY.md#link-previews).
The client action `unfurl` never asks the server about a link in an
encrypted space (`{skipped: "e2ee"}`) and adds a ready `card` (`kind:
"link"`: title, Site, Description, Link) to put on a post.

**Client conventions.** These use existing ops only: `dm {handles}` finds
the `dm` space whose members are exactly you and them, or makes one
(`space_create kind: dm`, then `member_set` each). `forward {target,
space | post, note?}` writes a new post (or a comment) with the original
quoted and a `forwarded` card (`From`, `Space`, `Original date`,
`Original`: the id), and refuses to forward out of an encrypted space into
one that isn't. `create_from_template {template, name}` makes a space,
its posts (pinning those marked `pin`) and lists from a template:
`{topic, kind, project, posts: [{title, body, type, pin}], lists: [{name,
view, columns}]}`; `templates` lists the built-in ones (`community`,
`incident`, `project`, `support`, `team`) and `space_template {space}`
makes one from a space.

## More everyday chat (`mute`, `folders`, `categories`, `receipts`, `translate`, `space_export`, `saved` 2, `scheduled` 2, `search` 2)

Server-kept like the features above, none an op. Routes need a session.

**Personal state, kept in step** (`mute`, `folders`). Mutes, folders and
settings are a person's own, the same on all their devices. Each change
bumps a revision; a device asks `GET /v1/personal?since=<rev>` on every
sync and gets `{rev, changed: false}` or `{rev, changed: true, mutes,
folders, prefs}`, and keeps them in its library (meta `mutes`, `folders`,
`personal_prefs`).

| Route | |
|---|---|
| `PUT /v1/mutes {target, on?, until?, mentions?}` | mute (default) or unmute a space you're in, or a post or comment you can read (a comment mutes its post); `until` (ms) ends it; `mentions` (default true) lets direct mentions of you through → `{target, kind: space\|post, muted, until, mentions}` |
| `GET /v1/mutes` | `[{target, kind, name, until, mentions, muted_at}]`, ended ones left out |
| `GET /v1/folders`, `PUT /v1/folders {id?, name?, spaces?, position?}`, `DELETE /v1/folders/{id}` | your folders, `[{id, name, position, spaces: [space ids, in order]}]`; a space is in one folder at a time (putting it in one takes it out of another); at most 100 |
| `PUT /v1/personal/prefs {read_receipts?, translate_to?, auto_translate?}` | `read_receipts` true, false or null (the default, on); `translate_to` a language tag (`en`, `pt-BR`) or null; `auto_translate` needs `translate_to` → `{read_receipts, read_receipts_set, translate_to, auto_translate}` |

A muted space's or post's activity is left out of Needs you, agent
reports, Following and the rest of the lanes, and off-app deliveries of
mentions (the Tuyeres) skip it, except a direct mention of you ("…
mentioned you") when `mentions` is true. `@everyone`, groups and keywords
stay quiet. `spaces` marks `muted: true`.

**Categories** (`categories`). The server's ordered categories of spaces,
like Discord's.

| Route | |
|---|---|
| `GET /v1/categories` | `[{id, name, position, spaces: [{space, name, kind, position}]}]`, each with only the spaces the caller is in or could join |
| `POST /v1/categories {id?, name?, position?, delete?}` | server admins: make (no id), rename, move or delete one (its spaces are then in none); audited |
| `PUT /v1/spaces/{id}/category {category: id \| null, position?}` | `manage.space` there (`perms::can`) or a server admin; `position` puts it at that place and numbers the rest again |

**Read receipts** (`receipts`).

| Route | |
|---|---|
| `PUT /v1/spaces/{id}/receipts {on}` | `manage.space`; in a `dm` space any member |
| `GET /v1/spaces/{id}/receipts` | `{space, on, e2ee, shown, why}`: `why` says in words why they don't show (off here, you turned yours off, or not everyone in an encrypted space turned theirs on) |
| `GET /v1/receipts?post=` | `{…status, post, readers: [{account, handle, name, upto, upto_kind: post\|comment, all, seen_at}], unread: [handles]}` |

Off by default everywhere, direct messages included (Slack and Discord
have none; a direct message turns them on with one switch). Readers come
from `readstate` (`seen_seq`): `upto` is the last comment they had seen
(or the post), `all` whether they had seen everything. People who set
`read_receipts: false` are left out and see no one's. In an encrypted
space they show only when every person in it has set `read_receipts:
true` themselves.

**Translation** (`translate`).

| Route | |
|---|---|
| `POST /v1/translate {target, to?}` | a post's (title and body) or a comment's text in `to` (default: your `translate_to`) by the server's AI for translation (as `ai.complete`, with its spend and an hourly limit of its own) → `{target, kind, to, text, model, cached, same}`, for a post also `title` and `body`; `same` when it was in that language already; kept per text (SHA-256) and language until it is edited or deleted. Code, links and @mentions aren't given to the AI. Refused in encrypted spaces and where the space turned it off |
| `POST /v1/translate/text {space, text, to?}` | version 2: words you're about to send to that space, up to 40,000 bytes → `{space, to, text, model, same}`; nothing is sent or kept |
| `GET /v1/translate/status` | version 2: `{on, model, local, off, closed}`: whether there is an AI for it, whether that runs on the server itself, your spaces that turned it off, and those no server AI may read (encrypted, or by their AI label) |
| `GET`, `PUT /v1/admin/translate-ai {provider?, model?, endpoint?, key?}` | version 2, server admins: the AI that translates → `{provider, model, endpoint, has_key, uses: {on, provider, model, local}}`. `provider` empty: the server's own AI and key; `off`: none; or as in `PUT /v1/admin/ai`. `model` empty: that provider's small model, or the server's own where none is known. Another provider or endpoint forgets the key unless one is given |
| `PUT /v1/spaces/{id}/translate {on}` | `manage.space`; off deletes what was kept |

`auto_translate` is a preference for apps: translate what isn't in
`translate_to` as it's shown. In an encrypted space the client action
answers `{skipped: "e2ee"}` without asking.

**Space exports** (`space_export`).

| Route | |
|---|---|
| `POST /v1/exports {space, scope: space \| mine}` | `space`: `manage.space` or `community.manage`; `mine`: any member. Not encrypted spaces; two at a time per person → `{export, state: queued}` |
| `GET /v1/exports`, `GET /v1/exports/{id}` | yours: `{export, space, scope, state: queued\|running\|done\|failed\|expired, error, size, digest, created_at, expires_at, download}` |
| `GET /v1/exports/{id}/download` | the ZIP (`application/zip`), only to whoever asked, for 7 days |

The ZIP has `space.json` (`{format: "blastfurnace.space-export",
version: 1, scope, space, members, pins, posts: [{id, title, body,
author, comments, reactions, files}]}`; in `mine`, others' posts keep only
their title, for context, with your comments), `space.md`, `index.html`,
`files/<id>-<name>` (256 MiB in all; past that a file is `left_out`),
`bundle.json` (`{bundle: {format, entries: signed events, devices:
[{id, account, public}]}, digest, sig}`; in `mine` only your events) and
`manifest.json` (`{manifest: {format, version, export, files: {path:
sha256}, key}, digest, sig}`). `sig` is the @furnace key's signature
(base64url) over the canonical JSON of `manifest` with context
`blastfurnace-space-export-v1` (`bundle`: `blastfurnace-space-bundle-v1`).

**Saved-item reminders** (`saved` 2). `POST /v1/saved` takes `remind_at`
(ms): a Bellows reminder ("Saved: …") at that time; `null` takes it away,
and unsaving does too. `GET /v1/saved` adds `remind_at` and `reminder`.

**Scheduled messages in encrypted spaces** (`scheduled` 2). The server
still refuses them. The client keeps the op (not signed or sealed yet) in
its library (meta `held_scheduled`) and, at the first sync after its
time, signs, seals and sends it; `schedule` answers `{id: hs_…, state:
held, on_device: true}`, and `scheduled` and `schedule_cancel` cover
them. Sealing when it goes, not when it's written, keeps it readable: an
MLS message is bound to the group's epoch and the sender's ratchet when
it's sealed, and members may join or leave in between.

**Link previews** are limited to `unfurls_per_hour` fresh fetches per
person (an admin setting, default 120); past it, 429 `slow down`.

### Search (`search` 2)

Search runs on the device, over its own encrypted index, so it works the
same in encrypted spaces. `find {query}`:

```
query    = term *(" " term)
term     = word | "-" word | phrase | "-" phrase | filter | "any:"
phrase   = DQUOTE text DQUOTE
filter   = "kind:" kind | "is:" kind | "from:" handle | "by:" handle
         | "in:" space-id | "space:" space-id | "in:#" space-name | "in:@" handle
         | "before:" day | "after:" day | "on:" day | "during:" (year | year "-" month)
         | "has:" ("file" | "link" | "image" | "poll" | "task" | "pin")
         | "is:" ("unread" | "saved" | "pinned" | "thread" | "mine")
         | "mentions:" ["@"] (handle | "me")
kind     = "post" | "comment" | "code" | "task" | "run" | "list" | "library" | "memory" | "event"
day      = YYYY "-" MM "-" DD
```

All words and phrases must match (the last word as a prefix), except
after `any:`; `-word` and `-"a phrase"` must not. Filters of one name
narrow together (`in:#a in:#b` is spaces named both). `in:#name` matches
a space's name (spaces as `-` too, any case); `in:@ken` is the direct
message with Ken. `has:` and `is:` (other than kinds) and `mentions:`
are answered from the replica after the index: attachments (`image` is an
`image/*` one), links (`http://` or `https://` in the text), polls and
tasks on the post, pins and saved items (asked of the server once per
search), read marks (`unread`: newer than you last saw, not yours),
comments (`thread`: a comment, or a post with any), authorship (`mine`)
and mention records. Only posts, comments, tasks and runs pass these
filters, and the Library, team memory and calendar aren't searched with
them. An unknown `has:` or `is:` value is an ordinary word.

## Reduce noise (`noise`)

Server-kept like `mute`, none an op. A person's own setting for how much
reaches them; only they see or change it, and it applies on every device,
to push wake-ups and to deliveries off the app (Tuyeres: email and
messaging apps). The rules are one function, `blastfurnace_proto::noise`,
which the server and every client run, so Needs you works the same
offline.

| Route | |
|---|---|
| `GET /v1/noise` | `{level, until?, previous?, agents?, bots?, reactions?, threads_i_follow_only?, rules: {source: mute\|digest\|results_only}, effective: {level, agents, bots, reactions, threads_i_follow_only}, expired, bot_accounts: [ids]}` |
| `PUT /v1/noise {level?, until?, agents?, bots?, reactions?, threads_i_follow_only?}` | change it; `level` resets the parts not given; `until` (ms, to come) makes it last until then, and `previous` is what comes back after; a timed level on a timed level goes back to the first one's `previous`, and changing only a part leaves a timed level timed |
| `GET /v1/noise/suggestions?days=14` | `[{target, kind: space\|post\|agent\|bot\|person\|workflow, name, volume, opened, replied, score, suggest: mute\|digest\|results_only\|unfollow, reason}]`, best first, at most 30 |
| `POST /v1/noise/apply {items: [{target, kind, action}]}` | `{id, applied}`; all or nothing |
| `POST /v1/noise/undo {id}` | `{id, undone}`; a batch of yours, once |
| `GET /v1/noise/digest?since=` | `{since, until, total, groups: [{kind: agent_progress\|bot\|reaction\|hidden, count}], spaces: [{space, name, count, top: [{post, title, count}]}]}`; `since` defaults to a day ago |

`GET /v1/personal` carries it as `noise`; devices keep it in their
library (meta `noise`, and `noise_bots` from `bot_accounts`).

**Levels.** `all` changes nothing. `less` defaults to `agents: results`
(an agent's progress folds, its results show), `bots: digest` (bots'
posts fold into the daily digest) and `reactions: false` (reactions
fold); each can be set. `essential` keeps only essential things and
ignores the parts. `threads_i_follow_only` hides what happens in threads
you don't follow or take part in.

**Classification.** Each thing is a signal from a source (person, agent,
or bot: @furnace and bot apps):

- Essential, shown at every level and past every rule: a direct mention
  of you by a person or an agent, a task given to you, a run waiting for
  your approval, a finished run waiting for your review, a failure of a
  run you asked for, a missed SLA target (`sla` card, state breached) and
  your own reminders.
- A rule for the source (`rules`, set by `noise_apply`): `mute` hides,
  `digest` folds (bots, agents) or hides (people), `results_only` folds an
  agent's progress. A workflow's rule matches what it wrote (the server
  records each workflow's events in `srv_workflow_outputs`; clients see
  them as @furnace's).
- At `essential`, everything else is hidden. With
  `threads_i_follow_only`, so is what's in threads you don't follow.
- Reactions follow `reactions`; digests and bots' posts (and a bot's
  mention of you) follow `bots`; agents' progress and results follow
  `agents`; the rest shows.

A verdict is show, fold (`agent_progress`, `bot`, `reaction`) or hide.
Only show raises Needs you or agent reports, wakes a device or goes out
by email or a messaging app; folded and hidden things go into the digest.
Feed rows (`feed`, and the cards in `lanes`' Following and Everything
else) carry `noise: {fold}` or `noise: {hide: true}`, worked out from the
row's latest activity; `activity` rows carry it too (reactions fold).
A row that's in your Needs you or agent reports, or whose latest activity
is yours, is never marked; once you've read it, it is classified like any
other.
Mutes (`mute`) still apply as before.

**Suggestions** come from the last `days` (1 to 90): `volume` is what
others wrote there (posts and comments), `opened` how many of those
threads you read since (your read marks, `readstate`), `replied` how often
you wrote in them. `score` is `volume × (1 − min(1, (opened + 2 ×
replied) / volume))`; sources under 3 items, or already muted, are left
out.

**Privacy.** Suggestions count only the caller's own read marks and
writing; no route takes another person, and nothing reads anyone else's
read marks. Read marks themselves stay as `readstate` keeps them: only
you see your own.

**Apply and undo.** `space` and `post`: `mute` or `digest` (a mute that
lets direct mentions through, so the space's activity reaches you only in
the digest); `post`: `unfollow` (read state, synced to your devices);
`agent`: `mute`, `digest`, `results_only`; `bot`, `person`, `workflow`:
`mute`, `digest`. Each item notes what it replaced (a mute's `until` and
`mentions`, whether you followed, a rule), and undo puts that back, last
first.

**Digest.** Once a day at the person's digest hour, the Bellows digest
(@furnace's direct message, and the `digest` delivery) adds "What you
missed" for anyone whose setting folds or hides things: counts by kind and
the busiest threads of the top spaces. Past digests aren't counted. At
`essential` the direct message is still posted, but doesn't go out by
email or a messaging app.

## Sign-offs (`signoffs`)

Several people approve a post, or object to it, and everyone sees who has
and who hasn't. Spec §5.19 and §6.13 are normative for the ops.

**Who.** A request has 1 to 10 rules, and all of them must be met. A rule
asks for named people, a user group, everyone in the space, or whoever
holds one of some roles, and needs all of them (the default), any one, or a
number:

```json
{"action": "signoff_request", "post": "p_…", "ask": "Ship 2.0 on Friday?", "due_in_days": 3, "rules": [
  {"group": "@design"},
  {"label": "Lead", "roles": ["reviewer", "admin"], "need": "any"},
  {"everyone": true, "need": 5}]}
-> {"signoff": "so_…", "post": "p_…"}
```

`admin` takes in the owner. Agents, guests (for `everyone`), whoever asks
and whoever wrote the post are left out unless a rule names them or their
group does; agents never sign. The people are written into the signed
request, so it says for good who was asked. Someone who joins later isn't
asked until it is asked again (`signoff_change {signoff, again: true}`),
and someone who left the space or the role can't answer; when too few are
left, `stuck` is true.

**Answering.** `signoff_answer {signoff, decision, digest, note?}` signs the
answer on the person's device over `digest`, the fingerprint of the post's
title, text and files, the ask and the rules. Take `digest` from the
`signoffs` answer that was on their screen: when the post has changed
since, the answer is refused (`changed:`) and nothing is recorded. An
answer can be changed or withdrawn until the sign-off is approved. One
rejection ends it only when a rule can't be met without that person.

**When the post changes.** An edit of its words or files starts a new
round, where everyone signs anew, also after it was approved. Earlier
rounds stay in `history`. Comments, reactions and a card's own content
(such as a pull request's commits) don't start one, so a sign-off on a pull
request's post covers the post and not the code.

**Saved rules.** A space admin saves the rules for a kind of task
(`signoff_policy {space, name, rules, due_days?}`), and a request that
names `policy` follows them to the letter. The space doesn't make anyone
use them.

**Being asked.** An open sign-off stays under "needs you" (`lanes`) until
it's answered, whether or not the post was read. On people's own channels
the server tells them when they're asked, a day before the date, and each
day after it, five at most; whoever asked hears how it ended. The date
closes nothing.

`signoffs {space?, post?, signoff?, state?, waiting?}` lists them from the
device's own copy, each worked out from the signed events, with the event
id of every answer. `signoff_change` moves the date, cancels or asks again
(whoever asked, or a space admin). Asking can be granted to an assistant
connected over MCP; answering and changing can't.

A sign-off is a record. It doesn't hold back a merge, a release or anything
else by itself. There are none in end-to-end encrypted spaces, and the web
client doesn't show them yet.
