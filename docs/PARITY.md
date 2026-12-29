# Slack and Discord: what Blastfurnace has

This page lists everyday Slack and Discord messaging features and says what
does the same job in Blastfurnace: the feature (and its action names), or
"missing". It was written by checking the code, not only the docs. It's for
teams deciding whether they can move, and for us, to see what's left.

**Status** is **yes** (there now), **new** (added with this page), **in
progress** (being built now) or **missing**. Actions are the client actions
(`blastfurnace help` lists them). Features are the names a server lists in
`/.well-known/blastfurnace`.

## How the two map

| Slack | Discord | Blastfurnace |
| --- | --- | --- |
| Workspace | Server (guild) | A server: one Blastfurnace host, many spaces |
| Channel | Text channel | A space (`create_space`); `open` ones can be joined, `closed` and `secret` ones are invite-only |
| Message | Message | A post (`post`): a title and a body. Short messages get a title from their first line |
| Thread | Thread, reply | Comments on the post (`comment`), which can nest (`parent`) |
| — | Category | Categories (`categories`, `category`, `space_category`): the server's, ordered, made by server admins; and your own folders (`folder`, `folders`), the same on all your devices |
| — | Forum channel | A space whose posts are the topics; public ones are The Forecourt (`forecourt`) |
| DM, group DM | DM, group DM | A `dm` space: `dm {handles}` finds or makes it |

## Messaging

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Direct messages | yes | `create_space kind: dm`; `dm {handles: [ken]}` finds the one you have or makes it |
| Group direct messages | **new** | `dm {handles: [ken, mia]}`: exactly these people; made once, found after |
| Channels | yes | Spaces: `create_space`, `joinable`, `join`, `leave`, `add_member` |
| Threads | yes | Comments on posts, nested (`comment`, `tree`); a comment can become a post of its own (`branch`) |
| Replies (quote reply) | yes | `comment {parent}`; Discord replies import as comments in the same thread |
| Edit and delete | yes | `edit_post`, `edit_comment`, `delete` (erased on every replica) |
| Message edit history | yes | `versions {target}` |
| Reactions | yes | `react` |
| Formatting, code blocks | yes | Markdown; fenced code is searchable on its own (`find kind:code`), and `share` sends lines of a file |
| Mentions of a person | yes | `@handle`; shows in Needs you (`lanes`) and reaches you off the app (the Bellows, Tuyeres) |
| `@here`, `@channel`, `@everyone` | **new** | Mention every member of the space; shows in Needs you as "mentioned @everyone". No one can take those handles |
| User groups (`@design`) | **new** | `usergroup {handle, members}`, `usergroups`, `usergroup_delete`; mentioning `@design` reaches its members in that space. Feature `usergroups` |
| Pins | **new** | `pin {target}`, `pins {space}`: posts and comments, shown to the space. Feature `pins` |
| Saved items, bookmarks | **new** | `save {target, note?, remind_at?}`, `saved`; only you see them. `remind_at` (or `remind_in_minutes`) sets a Bellows reminder about it. Feature `saved` 2 |
| Scheduled messages | **new** | `schedule {space, title, … | post, body; at | in_minutes}`, `scheduled`, `schedule_cancel`. Your device signs it now; the server sends it then. In an encrypted space your device keeps it and sends it, sealed, at its first sync after the time. Feature `scheduled` 2 |
| Repeating messages | **new** | `schedule_repeat`, with calendar rules, fill-in words and a list to change, skip and pause them. Feature `scheduled.repeat` |
| Reminders | yes | `remind` (at a time, repeating, if no one replies, until resolved, when a build finishes), `nudge` |
| Link previews (unfurls) | **new** | `unfurl {url, space?}`: Open Graph and oEmbed, fetched safely by the server (see SECURITY.md); never in encrypted spaces. Feature `unfurl` |
| File previews | yes | Attachments (`files.attachments`) keep type, size and image dimensions; apps preview them |
| Message forwarding, share message | **new** | `forward {target, space | post, note?}`: quoted, with a `forwarded` card saying who wrote it and where |
| Message links | yes | Every post and comment has an id; `blastfurnace://` links open it (cards.links) |
| Translation | **new** | `translate {target, to?}`: the server's AI, kept per post and language; `personal_prefs {translate_to, auto_translate}`; a space admin turns it off (`translate_set`). Never in encrypted spaces (apps translate on the device). Feature `translate` |
| Polls | yes | One or several choices, a closing time, results |
| Custom emoji, stickers | yes | For a space or the whole server (`emoji`) |
| Slash commands | yes | Bot apps bring their own, with typed options (`apps.commands`) |

## Attention and presence

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Unread markers | yes | Unread counts per space (`spaces`), `mark_read`, `mark_unread`, `mark_space_read`, the same on every device (`readstate`) |
| Read receipts (who has seen it) | **new** | `receipts {post}`: who has read it and how far down its comments. Off until a space admin turns them on (`receipts_set`; in a direct message either person); off by default in direct messages too, as neither Slack nor Discord has them. `personal_prefs {read_receipts: false}` keeps yours private and hides others' from you. In an encrypted space only when every member turned theirs on. Feature `receipts` |
| Presence | **new** | `presence`: active, away or dnd, from when someone last used the server. Feature `status` |
| Custom status | **new** | `set_status {emoji, text, until | in_minutes}` |
| Do not disturb | **new** | `set_status {dnd_minutes}`: quiet like quiet hours until it ends |
| Notification schedule | yes | Quiet hours and time zone (`bellows_me`, `delivery_prefs`) |
| Keyword notifications | **new** | `set_keywords`, `keywords`: new posts and comments with them show in Needs you. Feature `keywords` |
| Mute a channel | **new** | `mute {target: space or post, until? | in_minutes?, mentions?}`, `unmute`, `mutes`: nothing in Needs you or off the app, except direct mentions (unless `mentions: false`); the same on all your devices. Feature `mute` |
| Follow a thread | yes | `follow`, the Following lane |
| Notification digest | yes | The Bellows' daily digest, and mail digests (`stakeholder_digest`) |

## Search

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Search | yes | `find` (everything) and `search` (posts), on the device, in any language |
| `from:` | yes | `from:handle` (or `by:`) |
| `in:` | yes | `in:space-id` (or `space:`) |
| `before:`, `after:` | yes | `before:2026-12-01`, `after:2026-11-01` |
| `has:`, `is:`, `mentions:`, `in:#name`, `during:` | **new** | `has:file|link|image|poll|task|pin`, `is:unread|saved|pinned|thread|mine`, `mentions:@x`, `in:#name`, `in:@handle`, `on:`/`during:`, `"phrases"`, `-word`. On the device, so encrypted spaces too ([protocol/chat.md](protocol/chat.md#search-search-2), Search). Feature `search` 2 |

## Calls

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Huddles, voice and video channels | yes | `huddle_start` and voice rooms; more than 6 people need a LiveKit server you run. Not in the web client. Meeting notes from other tools come in today (`meetings`) |
| Screen sharing | yes | In huddles and voice rooms, in clients that support it |

## Where it runs

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Mac, iPhone and iPad | yes | Smithy, on the client core here |
| Windows, Linux, Android, any browser | **new** | The web client at `/web`: spaces, direct messages, threads, search, files, mentions, notifications while it's open, and agents' runs. No encrypted spaces or calls there yet |
| Terminal | yes | `blastfurnace` |

## Working together

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Shared channels (Slack Connect) | yes | Federation (`federation_invite`): a space shared with another company's Blastfurnace, files and voice rooms included; Weld (`weld_*`): a space shared with another company's Slack |
| Workflows | yes | `workflows`, `workflow_save`, with triggers from forms, the Bellows and schedules; `workflow_simulate` |
| Canvases, docs | yes | The Library (`library_write`), with attachments |
| Lists | yes | `list_create`, `list_item` (table, list or board) |
| Forms | yes | `form_create` (internal or public) |
| Tasks | yes | `task`, `tasks`, goals, Gantt charts |
| Incoming webhooks | yes | Integration tokens (`integration_token_create`), space hooks (`space_hook_create`), forge webhooks |
| Outgoing webhooks, bots | yes | Integrations and agents (`agent_start`, MCP); bot apps with commands |
| Apps directory | yes | Apps and communities opt in (`community.directory`) |

## Communities (Discord)

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Roles and permissions | yes | Owner, admin, reviewer, member, guest, agent per space, and custom roles |
| AutoMod | yes | Moderation rules (`automod`), and the secret firewall on every post |
| Events | yes | Community events with replies (`events.rsvp`), and the calendar (`calendar_add`) |
| Server templates | **new** | `templates`, `create_from_template {template, name}`, `space_template {space}` (topic, kind, pinned posts and lists, no conversation) |
| Community discovery | yes | Open spaces are listed on the server (`joinable`), servers by name (`find_server`) and in the Hub (`hub_publish`); communities opt in to a directory (`community.directory`) and guests join by link |
| Onboarding, rules screening | partial | The `community` template pins a Rules post; asking people to accept rules before posting is being built with community spaces |
| Forum channels | yes | Spaces of topic posts; public: The Forecourt (`forecourt`), with votes |
| Announcement channels | yes | Announcement posts (`type: announcement`) and space hooks; following another server's channel is federation |

## Data

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Import from Slack | yes | The Smelter: a workspace export (`smelter_preview`, `smelter_import`) |
| Import from Discord | **new** | The Smelter: DiscordChatExporter's JSON (`source: discord`), with its media attached; and anyone's own data package (their direct and group messages, as direct messages here); see [protocol/smelter.md](protocol/smelter.md) |
| Export your data | **new** | `space_export {space, scope: space | mine}`: a ZIP of Markdown, HTML, JSON and the files, with a bundle of the signed events and a signed manifest; `space_exports`, `space_export_download`; kept 7 days. Admins export the space, anyone their own words. Not encrypted spaces (every device has the replica). Feature `space_export` |
| End-to-end encryption | yes | `create_space e2ee: true` (Slack and Discord have none) |
| Accessibility | partial | The apps use the platforms' own controls (VoiceOver, Dynamic Type); the actions are all text, so anything can drive them. No audit yet |

## Follow-ups

Done: muting, search filters, read receipts, folders and categories, space
export, translation, saved-item reminders, scheduled messages in encrypted
spaces, the Discord data package and media, and a link preview limit per
person (`unfurls_per_hour`).

Left:

1. `has:reaction` in `find`.
2. The Smelter putting a Discord channel's category into a server category
   (today it stays in the space's name).
3. Read receipts in encrypted spaces kept by the devices themselves (today
   the server's read state, shown only when everyone agreed).
4. Translating in encrypted spaces on the device (the apps' job).
